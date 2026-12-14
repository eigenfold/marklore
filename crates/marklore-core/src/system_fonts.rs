//! Installed system font enumeration and classification into 8 reading/UI/code
//! classes, matching Electron `desktop/system-fonts.mjs` and Quiet.md's
//! `font_classes.rs` (MIT): reads only the needed OpenType/TrueType tables
//! (`name`, `cmap`, `OS/2`, `post`) and counts a family as Chinese at >= 99%
//! of the 3,500 first-level characters (`cjk_level1::LEVEL1`).

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::cjk_level1::LEVEL1;
use crate::font_sfnt::{
    CmapTable, directory_size, face_offsets, read_cmap, read_names, table_directory, u16_be, u32_be,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontClass {
    Hei,
    Song,
    Kai,
    Yuan,
    Mono,
    LatinSerif,
    LatinSans,
    Other,
}

impl FontClass {
    pub const ALL: [Self; 8] = [
        Self::Hei,
        Self::Song,
        Self::Kai,
        Self::Yuan,
        Self::Mono,
        Self::LatinSerif,
        Self::LatinSans,
        Self::Other,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Hei => "hei",
            Self::Song => "song",
            Self::Kai => "kai",
            Self::Yuan => "yuan",
            Self::Mono => "mono",
            Self::LatinSerif => "latin-serif",
            Self::LatinSans => "latin-sans",
            Self::Other => "other",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hei => "黑体", // i18n-key
            Self::Song => "宋体", // i18n-key
            Self::Kai => "楷体·手写", // i18n-key
            Self::Yuan => "圆体", // i18n-key
            Self::Mono => "等宽", // i18n-key
            Self::LatinSerif => "西文衬线", // i18n-key
            Self::LatinSans => "西文无衬线", // i18n-key
            Self::Other => "其他", // i18n-key
        }
    }

    pub const fn is_chinese(self) -> bool {
        matches!(self, Self::Hei | Self::Song | Self::Kai | Self::Yuan)
    }
}

pub const CHINESE_SHARE: f32 = 0.99;

static LEVEL1_CODES: LazyLock<Vec<u32>> =
    LazyLock::new(|| LEVEL1.chars().map(|c| c as u32).collect());

pub fn han_share(cmap: &CmapTable) -> f32 {
    let codes = &*LEVEL1_CODES;
    let found = codes.iter().filter(|&&cp| cmap.glyph(cp) != 0).count();
    found as f32 / codes.len() as f32
}

pub fn covers_chinese(share: f32) -> bool {
    share >= CHINESE_SHARE
}

fn known_class(name_lower: &str) -> Option<FontClass> {
    match name_lower {
        "pingfang sc" | "pingfang tc" | "heiti sc" | "heiti tc" | "stheiti"
        | "hiragino sans gb" | "microsoft yahei" | "microsoft yahei ui"
        | "microsoft jhenghei" | "microsoft jhenghei ui" | "dengxian" | "simhei" => {
            Some(FontClass::Hei)
        }
        "songti sc" | "songti tc" | "stsong" | "simsun" | "nsimsun" | "simsun-extb"
        | "simsun-extg" | "fangsong" | "stfangsong" | "mingliu" | "pmingliu" => {
            Some(FontClass::Song)
        }
        "kaiti sc" | "kaiti tc" | "stkaiti" | "kaiti" | "biaukai" | "dfkai-sb" => {
            Some(FontClass::Kai)
        }
        "yuanti sc" | "yuanti tc" => Some(FontClass::Yuan),
        "georgia" | "times new roman" | "times" | "palatino" | "palatino linotype"
        | "cambria" | "constantia" | "book antiqua" | "sitka text" => {
            Some(FontClass::LatinSerif)
        }
        "arial" | "helvetica" | "helvetica neue" | "segoe ui" | "segoe ui variable"
        | "verdana" | "tahoma" | "calibri" | "candara" | "corbel" | "trebuchet ms"
        | "bahnschrift" => Some(FontClass::LatinSans),
        "consolas" | "courier new" | "cascadia code" | "cascadia mono"
        | "lucida console" | "menlo" | "monaco" | "sf mono" => Some(FontClass::Mono),
        _ => None,
    }
}

pub fn is_symbol_family(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "webdings"
            | "wingdings"
            | "wingdings 2"
            | "wingdings 3"
            | "symbol"
            | "marlett"
            | "mt extra"
            | "segoe ui emoji"
            | "segoe ui symbol"
            | "segoe mdl2 assets"
            | "segoe fluent icons"
            | "hololens mdl2 assets"
            | "noto color emoji"
            | "apple color emoji"
    )
}

const MONO_WORDS: &[&str] = &["mono", "code", "typewriter", "courier", "console", "等宽"]; // i18n-ignore: font family classifier keywords
const KAI_WORDS: &[&str] = &[
    "楷", "kai", "手写", "hand", "行书", "xingkai", "隶", "libian", "魏碑", "weibei", "xiaolai", // i18n-ignore: font family classifier keywords
    "klee",
];
const YUAN_WORDS: &[&str] = &["圆", "圓", "yuan", "round", "maru"]; // i18n-ignore: font family classifier keywords
const SONG_WORDS: &[&str] = &[
    "宋", "明", "song", "ming", "serif", "mincho", "myeongjo", "batang", "仿宋", "fang", // i18n-ignore: font family classifier keywords
];
const SERIF_WORDS: &[&str] = &[
    "serif", "times", "roman", "garamond", "book", "old style", "caslon", "didot", "bodoni",
    "minion",
];

fn has_keyword(names: &[String], keys: &[&str]) -> bool {
    names.iter().any(|n| {
        let low = n.to_lowercase();
        keys.iter().any(|k| low.contains(k))
    })
}

fn by_names(names: &[String], mono: bool, chinese: bool) -> FontClass {
    if mono || has_keyword(names, MONO_WORDS) {
        return FontClass::Mono;
    }
    if chinese {
        if has_keyword(names, KAI_WORDS) {
            return FontClass::Kai;
        }
        if has_keyword(names, YUAN_WORDS) {
            return FontClass::Yuan;
        }
        if has_keyword(names, SONG_WORDS) {
            return FontClass::Song;
        }
        return FontClass::Hei;
    }
    if has_keyword(names, SERIF_WORDS) && !has_keyword(names, &["sans"]) {
        return FontClass::LatinSerif;
    }
    FontClass::LatinSans
}

#[derive(Clone, Debug)]
pub struct ClassifyInput<'a> {
    pub names: &'a [String],
    pub latin: bool,
    pub han: f32,
    pub mono: bool,
    pub family_class: u8,
    pub panose: [u8; 3],
}

pub fn classify(input: &ClassifyInput<'_>) -> FontClass {
    let chinese = covers_chinese(input.han);
    for name in input.names {
        if let Some(known) = known_class(&name.to_lowercase())
            && (!known.is_chinese() || chinese)
        {
            return known;
        }
    }
    if input.mono && input.latin && !chinese {
        return FontClass::Mono;
    }
    if !chinese && input.han >= 0.2 {
        return FontClass::Other;
    }
    if !input.latin && !chinese {
        return FontClass::Other;
    }
    if !chinese {
        let [ptype, _, pserif] = input.panose;
        if matches!(input.family_class, 1..=5 | 7) || (ptype == 2 && (2..=10).contains(&pserif)) {
            return FontClass::LatinSerif;
        }
        if input.family_class == 8 || (ptype == 2 && pserif >= 11) {
            return FontClass::LatinSans;
        }
    }
    by_names(input.names, false, chinese)
}

#[derive(Clone, Debug, PartialEq)]
pub struct FaceAnalysis {
    pub family: String,
    pub zh: String,
    pub class: FontClass,
    pub han: f32,
    pub latin: bool,
    pub symbol: bool,
    pub weight: u16,
    pub italic: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemFontFamily {
    pub family: String,
    pub zh: String,
    pub class: FontClass,
    pub han: f32,
    pub chinese: bool,
}

fn read_at(file: &mut File, offset: u64, length: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; length];
    let mut read = 0usize;
    while read < length {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    buf.truncate(read);
    Some(buf)
}

fn is_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
}

pub fn font_folders() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var_os("WINDIR")
            .or_else(|| std::env::var_os("SystemRoot"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        out.push(windir.join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            out.push(PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/System/Library/Fonts"));
        out.push(PathBuf::from("/Library/Fonts"));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join("Library").join("Fonts"));
        }
    } else {
        out.push(PathBuf::from("/usr/share/fonts"));
        out.push(PathBuf::from("/usr/local/share/fonts"));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join(".local").join("share").join("fonts"));
        }
    }
    out
}

pub fn analyze_file(path: &Path) -> Vec<FaceAnalysis> {
    let Ok(mut f) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = f.metadata() else {
        return Vec::new();
    };
    let size = meta.len() as usize;
    let Some(head) = read_at(&mut f, 0, size.min(12 + 4 * 64)) else {
        return Vec::new();
    };

    let mut faces = Vec::new();
    for offset in face_offsets(&head) {
        if offset + 12 > size {
            continue;
        }
        let Some(top) = read_at(&mut f, offset as u64, 12) else { continue };
        let Some(dir_len) = directory_size(&top, 0) else { continue };
        let Some(dir) = read_at(&mut f, offset as u64, dir_len) else { continue };
        let tables = table_directory(&dir, 0);

        let mut read_table = |tag: &[u8; 4], limit: usize, head_only: usize| -> Option<Vec<u8>> {
            let rec = tables.get(tag)?;
            if rec.offset.saturating_add(rec.length) > size {
                return None;
            }
            if head_only > 0 {
                read_at(&mut f, rec.offset as u64, head_only.min(rec.length))
            } else if rec.length <= limit {
                read_at(&mut f, rec.offset as u64, rec.length)
            } else {
                None
            }
        };

        let Some(name_bytes) = read_table(b"name", 1024 * 1024, 0) else { continue };
        let names = read_names(&name_bytes);
        if names.family.is_empty() {
            continue;
        }
        let cmap = read_table(b"cmap", 4 * 1024 * 1024, 0)
            .map(|b| read_cmap(&b))
            .unwrap_or_else(|| read_cmap(&[]));
        let os2 = read_table(b"OS/2", 4096, 0);
        let post = read_table(b"post", 0, 16);

        let latin = "aeosAEOS".chars().all(|c| cmap.glyph(c as u32) != 0);
        let han = han_share(&cmap);
        let family_class = os2.as_ref().filter(|b| b.len() >= 32).map_or(0, |b| b[30]);
        let panose = os2
            .as_ref()
            .filter(|b| b.len() >= 42)
            .map_or([0, 0, 0], |b| [b[32], b[33], b[35]]);
        let fixed = post
            .as_ref()
            .filter(|b| b.len() >= 16)
            .is_some_and(|b| u32_be(b, 12) != 0);
        let mono = latin && (fixed || (panose[0] == 2 && panose[2] == 9));
        let symbol = cmap.symbol
            || family_class == 12
            || panose[0] == 5
            || names.all.iter().any(|n| is_symbol_family(n));
        let name_list: Vec<String> = names.all.into_iter().collect();
        let class = classify(&ClassifyInput {
            names: &name_list,
            latin,
            han,
            mono,
            family_class,
            panose,
        });
        let weight = os2
            .as_ref()
            .filter(|b| b.len() >= 6)
            .map_or(400, |b| u16_be(b, 4));
        let italic = os2
            .as_ref()
            .filter(|b| b.len() >= 64)
            .is_some_and(|b| (u16_be(b, 62) & 1) == 1);

        faces.push(FaceAnalysis {
            family: names.family,
            zh: names.zh,
            class,
            han,
            latin,
            symbol,
            weight,
            italic,
        });
    }
    faces
}

/// Collapses faces to one entry per family (nearest upright 400), filtering out
/// symbol fonts and sorting by `FontClass` then family name.
pub fn families_of(faces: Vec<FaceAnalysis>) -> Vec<SystemFontFamily> {
    let mut best: BTreeMap<String, (i32, FaceAnalysis)> = BTreeMap::new();
    for face in faces {
        if face.symbol {
            continue;
        }
        let key = face.family.to_lowercase();
        let score = (face.weight as i32 - 400).abs() + if face.italic { 1000 } else { 0 };
        match best.get(&key) {
            Some((prev_score, _)) if *prev_score <= score => {}
            _ => {
                best.insert(key, (score, face));
            }
        }
    }
    let mut out: Vec<SystemFontFamily> = best
        .into_values()
        .map(|(_, f)| {
            let zh = if !f.zh.is_empty() && f.zh != f.family {
                f.zh
            } else {
                String::new()
            };
            SystemFontFamily {
                family: f.family,
                zh,
                class: f.class,
                han: (f.han * 1000.0).round() / 1000.0,
                chinese: covers_chinese(f.han),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.class
            .cmp(&b.class)
            .then_with(|| a.family.to_lowercase().cmp(&b.family.to_lowercase()))
            .then_with(|| a.family.cmp(&b.family))
    });
    out
}

pub fn scan_system_fonts(folders: &[PathBuf]) -> Vec<SystemFontFamily> {
    let mut faces = Vec::new();
    let mut seen = HashSet::new();
    fn walk(dir: &Path, depth: usize, seen: &mut HashSet<String>, faces: &mut Vec<FaceAnalysis>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let full = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if depth < 3 {
                    walk(&full, depth + 1, seen, faces);
                }
                continue;
            }
            if !is_font_file(&full) {
                continue;
            }
            let key = full.to_string_lossy().to_lowercase();
            if seen.insert(key) {
                faces.extend(analyze_file(&full));
            }
        }
    }
    for folder in folders {
        walk(folder, 0, &mut seen, &mut faces);
    }
    families_of(faces)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_covers_99_percent_rule_and_all_eight_classes() {
        assert!(covers_chinese(0.99));
        assert!(!covers_chinese(0.989));

        let c = |names: &[&str], latin, han, mono, family_class, panose| {
            let names: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
            classify(&ClassifyInput {
                names: &names,
                latin,
                han,
                mono,
                family_class,
                panose,
            })
        };

        // Chinese classes require >= 99% level-1 Han coverage even for KNOWN names.
        assert_eq!(c(&["Microsoft YaHei"], true, 0.995, false, 0, [0, 0, 0]), FontClass::Hei);
        assert_eq!(c(&["Microsoft YaHei"], true, 0.50, false, 0, [0, 0, 0]), FontClass::Other);
        assert_eq!(c(&["SimSun"], true, 1.0, false, 0, [0, 0, 0]), FontClass::Song);
        assert_eq!(c(&["KaiTi"], true, 0.99, false, 0, [0, 0, 0]), FontClass::Kai);
        assert_eq!(c(&["Yuanti SC"], true, 0.99, false, 0, [0, 0, 0]), FontClass::Yuan);

        // Unknown Chinese fonts classify by name keywords and fall back to Hei.
        assert_eq!(c(&["LXGW WenKai Screen"], true, 0.992, false, 0, [0, 0, 0]), FontClass::Kai);
        assert_eq!(c(&["Zhuque Fangsong"], true, 0.991, false, 0, [0, 0, 0]), FontClass::Song);
        assert_eq!(c(&["Source Han Sans Custom"], true, 0.991, false, 0, [0, 0, 0]), FontClass::Hei);

        // Monospace, Latin serif/sans, and Other (Japanese/Korean >= 20% Han or non-Latin).
        assert_eq!(c(&["Consolas"], true, 0.0, true, 0, [0, 0, 0]), FontClass::Mono);
        assert_eq!(c(&["Maple Mono CN"], true, 0.99, true, 0, [0, 0, 0]), FontClass::Mono);
        assert_eq!(c(&["Custom Mono"], true, 0.0, true, 0, [0, 0, 0]), FontClass::Mono);
        assert_eq!(c(&["Literata"], true, 0.0, false, 2, [0, 0, 0]), FontClass::LatinSerif);
        assert_eq!(c(&["Inter"], true, 0.0, false, 8, [0, 0, 0]), FontClass::LatinSans);
        assert_eq!(c(&["Unknown Font"], true, 0.0, false, 0, [2, 0, 4]), FontClass::LatinSerif);
        assert_eq!(c(&["Unknown Font"], true, 0.0, false, 0, [2, 0, 11]), FontClass::LatinSans);
        assert_eq!(c(&["Yu Mincho"], true, 0.55, false, 0, [0, 0, 0]), FontClass::Other);
        assert_eq!(c(&["Amiri"], false, 0.0, false, 0, [0, 0, 0]), FontClass::Other);
    }

    #[test]
    fn families_of_filters_symbols_picks_upright_400_and_sorts() {
        let faces = vec![
            FaceAnalysis {
                family: "Wingdings".into(),
                zh: String::new(),
                class: FontClass::Other,
                han: 0.0,
                latin: false,
                symbol: true,
                weight: 400,
                italic: false,
            },
            FaceAnalysis {
                family: "Inter".into(),
                zh: String::new(),
                class: FontClass::LatinSans,
                han: 0.0,
                latin: true,
                symbol: false,
                weight: 700,
                italic: true,
            },
            FaceAnalysis {
                family: "Inter".into(),
                zh: String::new(),
                class: FontClass::LatinSans,
                han: 0.0,
                latin: true,
                symbol: false,
                weight: 400,
                italic: false,
            },
            FaceAnalysis {
                family: "Microsoft YaHei".into(),
                zh: "微软雅黑".into(),
                class: FontClass::Hei,
                han: 1.0,
                latin: true,
                symbol: false,
                weight: 400,
                italic: false,
            },
        ];
        let out = families_of(faces);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].family, "Microsoft YaHei");
        assert_eq!(out[0].zh, "微软雅黑");
        assert_eq!(out[0].class, FontClass::Hei);
        assert!(out[0].chinese);
        assert_eq!(out[1].family, "Inter");
        assert_eq!(out[1].class, FontClass::LatinSans);
    }
}
