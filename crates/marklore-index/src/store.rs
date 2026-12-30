//! The notes held in memory, in the order a JavaScript Map keeps them
//! (insertion order; a note read again keeps its place).

use crate::parse::{parse_note, Anchor, Link};
use crate::paths::{basename, path_key};
use crate::search::{bare_name, rank, search_note, Found};
use indexmap::IndexMap;
use rayon::prelude::*;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// 512-bit bigram + 1024-bit unigram Bloom filter (192 bytes/note) over
/// lowercased note text for fast 1-char and multi-char term pre-filtering
/// without keeping the note body in RAM.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextBloom {
    bigrams: [u64; 8],
    unigrams: [u64; 16],
}

impl TextBloom {
    #[inline]
    fn mix(mut x: u64) -> u64 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    #[inline]
    fn bigram_bits(a: char, b: char) -> (usize, usize) {
        let x = Self::mix(
            u64::from(a).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ u64::from(b).wrapping_add(0xBF58_476D_1CE4_E5B9),
        );
        ((x as usize) & 511, ((x >> 9) as usize) & 511)
    }

    #[inline]
    fn unigram_bits(ch: char) -> (usize, usize, usize) {
        let x = Self::mix(u64::from(ch).wrapping_add(0x9E37_79B9_7F4A_7C15));
        (
            (x as usize) & 1023,
            ((x >> 10) as usize) & 1023,
            ((x >> 20) as usize) & 1023,
        )
    }

    #[inline]
    fn set_bit(words: &mut [u64], bit: usize) {
        words[bit >> 6] |= 1u64 << (bit & 63);
    }

    #[inline]
    fn has_bit(words: &[u64], bit: usize) -> bool {
        (words[bit >> 6] & (1u64 << (bit & 63))) != 0
    }

    pub fn from_lower(lower: &str) -> Self {
        let mut bloom = Self::default();
        let mut prev: Option<char> = None;
        for ch in lower.chars() {
            let (u1, u2, u3) = Self::unigram_bits(ch);
            Self::set_bit(&mut bloom.unigrams, u1);
            Self::set_bit(&mut bloom.unigrams, u2);
            Self::set_bit(&mut bloom.unigrams, u3);
            if let Some(p) = prev {
                let (b1, b2) = Self::bigram_bits(p, ch);
                Self::set_bit(&mut bloom.bigrams, b1);
                Self::set_bit(&mut bloom.bigrams, b2);
            }
            prev = Some(ch);
        }
        bloom
    }

    pub fn may_contain_term(&self, lower_term: &str) -> bool {
        let mut prev: Option<char> = None;
        for ch in lower_term.chars() {
            let (u1, u2, u3) = Self::unigram_bits(ch);
            if !Self::has_bit(&self.unigrams, u1)
                || !Self::has_bit(&self.unigrams, u2)
                || !Self::has_bit(&self.unigrams, u3)
            {
                return false;
            }
            if let Some(p) = prev {
                let (b1, b2) = Self::bigram_bits(p, ch);
                if !Self::has_bit(&self.bigrams, b1) || !Self::has_bit(&self.bigrams, b2) {
                    return false;
                }
            }
            prev = Some(ch);
        }
        true
    }
}

/// Deterministic FNV-1a 64-bit hash for change detection without retaining full note text.
pub fn text_hash(text: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in text.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Leading H1 plain title for non-index notes, extracted from the already-read text.
fn extract_title(name: &str, text: &str) -> Option<String> {
    if marklore_core::treeops::is_index_name(name) {
        return None;
    }
    marklore_core::treeops::leading_heading(text).map(|h| h.title)
}

pub struct Note {
    pub path: String,
    pub key: String,
    pub name: String,
    pub bare: String,
    pub title: Option<String>,
    pub mtime: f64,
    pub size: u64,
    pub content_hash: u64,
    pub bloom: TextBloom,
    inline_text: Option<(String, String)>,
    pub links: Vec<Link>,
    pub link_keys: Vec<String>,
    pub anchors: Vec<Anchor>,
    pub html_anchors: marklore_core::htmltarget::HtmlAnchorSet,
    pub heading_anchors: marklore_core::slug::HeadingAnchorSet,
    pub footnote_ref_counts: Box<[u32]>,
}

impl Note {
    /// Whether `anchor` resolves to an explicit anchor, footnote anchor, or
    /// heading (canonical or unambiguous legacy) in this note.
    pub fn has_anchor(&self, anchor: &str) -> bool {
        crate::parse::has_anchor(&self.html_anchors, &self.heading_anchors, &self.footnote_ref_counts, anchor)
    }

    /// Builds an in-memory indexed note holding its text (used by synthetic unit tests).
    pub fn new(path: &str, mtime: f64, text: String) -> Note {
        let text = text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text);
        let parsed = parse_note(&text, path);
        let name = basename(path);
        let title = extract_title(&name, &text);
        let size = text.len() as u64;
        let lower = text.to_lowercase();
        let bloom = TextBloom::from_lower(&lower);
        let content_hash = text_hash(&text);
        Note {
            path: path.to_string(),
            key: path_key(path),
            bare: bare_name(&name),
            title,
            name,
            mtime,
            size,
            content_hash,
            bloom,
            inline_text: Some((text, lower)),
            link_keys: parsed.links.iter().map(|l| path_key(&l.target)).collect(),
            links: parsed.links,
            anchors: parsed.anchors,
            html_anchors: parsed.html_anchors,
            heading_anchors: parsed.heading_anchors,
            footnote_ref_counts: parsed.footnote_ref_counts,
        }
    }

    /// Builds a disk-backed indexed note without retaining `text`/`lower` in memory.
    pub fn from_disk_text(path: &str, mtime: f64, text: &str) -> Note {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let parsed = parse_note(text, path);
        let name = basename(path);
        let title = extract_title(&name, text);
        let size = text.len() as u64;
        let lower = text.to_lowercase();
        let bloom = TextBloom::from_lower(&lower);
        let content_hash = text_hash(text);
        Note {
            path: path.to_string(),
            key: path_key(path),
            bare: bare_name(&name),
            title,
            name,
            mtime,
            size,
            content_hash,
            bloom,
            inline_text: None,
            link_keys: parsed.links.iter().map(|l| path_key(&l.target)).collect(),
            links: parsed.links,
            anchors: parsed.anchors,
            html_anchors: parsed.html_anchors,
            heading_anchors: parsed.heading_anchors,
            footnote_ref_counts: parsed.footnote_ref_counts,
        }
    }

    /// What search reads, without links and anchors (in-memory text kept).
    pub fn searchable(path: &str, mtime: f64, text: String) -> Note {
        let name = basename(path);
        let title = extract_title(&name, &text);
        let size = text.len() as u64;
        let lower = text.to_lowercase();
        let bloom = TextBloom::from_lower(&lower);
        let content_hash = text_hash(&text);
        Note {
            path: path.to_string(),
            key: path_key(path),
            bare: bare_name(&name),
            title,
            name,
            mtime,
            size,
            content_hash,
            bloom,
            inline_text: Some((text, lower)),
            links: Vec::new(),
            link_keys: Vec::new(),
            anchors: Vec::new(),
            html_anchors: marklore_core::htmltarget::HtmlAnchorSet::default(),
            heading_anchors: marklore_core::slug::HeadingAnchorSet::default(),
            footnote_ref_counts: Box::new([]),
        }
    }

    /// Disk-backed searchable note without links, anchors, or retained body text.
    pub fn searchable_from_disk(path: &str, mtime: f64, text: &str) -> Note {
        let name = basename(path);
        let title = extract_title(&name, text);
        let size = text.len() as u64;
        let lower = text.to_lowercase();
        let bloom = TextBloom::from_lower(&lower);
        let content_hash = text_hash(text);
        Note {
            path: path.to_string(),
            key: path_key(path),
            bare: bare_name(&name),
            title,
            name,
            mtime,
            size,
            content_hash,
            bloom,
            inline_text: None,
            links: Vec::new(),
            link_keys: Vec::new(),
            anchors: Vec::new(),
            html_anchors: marklore_core::htmltarget::HtmlAnchorSet::default(),
            heading_anchors: marklore_core::slug::HeadingAnchorSet::default(),
            footnote_ref_counts: Box::new([]),
        }
    }

    pub fn may_match(&self, terms: &[String]) -> bool {
        terms
            .iter()
            .all(|t| self.bare.contains(t.as_str()) || self.bloom.may_contain_term(t))
    }

    pub fn load_text_and_lower(&self) -> Option<(Cow<'_, str>, Cow<'_, str>)> {
        if let Some((text, lower)) = &self.inline_text {
            return Some((Cow::Borrowed(text.as_str()), Cow::Borrowed(lower.as_str())));
        }
        let raw = marklore_core::library::read_text_capped_limit(
            std::path::Path::new(&self.path),
            MAX_BYTES,
        )
        .ok()?;
        let stripped = raw.strip_prefix('\u{feff}').unwrap_or(&raw).to_string();
        let lower = stripped.to_lowercase();
        Some((Cow::Owned(stripped), Cow::Owned(lower)))
    }
}

pub enum Loaded {
    Remove(String),
    Keep,
    Put(String, Arc<Note>),
}

#[derive(Default, Clone, Copy, Debug)]
pub struct StoreMemStats {
    pub notes: usize,
    pub text_bytes: usize,
    pub lower_bytes: usize,
    pub path_bytes: usize,
    pub links_count: usize,
    pub links_bytes: usize,
    pub anchors_count: usize,
    pub anchors_bytes: usize,
    pub bloom_bytes: usize,
}

#[derive(Default)]
pub struct Store {
    pub notes: IndexMap<String, Arc<Note>>,
}

/// Read and parse one note (link-index.mjs `load`), without the store lock.
pub fn read_note(path: &str, fresh: bool, known_mtime: Option<f64>) -> Loaded {
    read_note_with(path, fresh, known_mtime.map(|m| (m, None)), true)
}

/// read_note, parsing links and anchors only when `links` is set.
pub fn read_note_with(path: &str, fresh: bool, known: Option<(f64, Option<u64>)>, links: bool) -> Loaded {
    let key = path_key(path);
    let Ok(info) = std::fs::metadata(path) else {
        return Loaded::Remove(key);
    };
    if !info.is_file() || info.len() > MAX_BYTES {
        return Loaded::Remove(key);
    }
    let mtime = info
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    let size = info.len();
    if !fresh && known.is_some_and(|(km, ks)| km == mtime && ks.is_none_or(|s| s == size)) {
        return Loaded::Keep;
    }
    let Ok(raw) = marklore_core::library::read_text_capped_limit(
        std::path::Path::new(path),
        MAX_BYTES,
    ) else {
        return Loaded::Remove(key);
    };
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut note = if links {
        Note::from_disk_text(path, mtime, text)
    } else {
        Note::searchable_from_disk(path, mtime, text)
    };
    note.size = size;
    Loaded::Put(key, Arc::new(note))
}

impl Store {
    /// Results of read_note, in the order the notes were found.
    pub fn apply(&mut self, loaded: Vec<Loaded>) {
        for l in loaded {
            match l {
                Loaded::Remove(key) => {
                    self.notes.shift_remove(&key);
                }
                Loaded::Keep => {}
                Loaded::Put(key, note) => {
                    self.notes.insert(key, note);
                }
            }
        }
    }

    pub fn remove(&mut self, paths: &[String]) -> bool {
        let mut any = false;
        for p in paths {
            any |= self.notes.shift_remove(&path_key(p)).is_some();
        }
        any
    }

    pub fn retain(&mut self, paths: &[String]) {
        let keep: std::collections::HashSet<String> = paths.iter().map(|p| path_key(p)).collect();
        self.notes.retain(|k, _| keep.contains(k));
    }

    pub fn snapshot(&self) -> Vec<Arc<Note>> {
        self.notes.values().cloned().collect()
    }

    pub fn mem_stats(&self) -> StoreMemStats {
        let mut s = StoreMemStats {
            notes: self.notes.len(),
            ..Default::default()
        };
        for note in self.notes.values() {
            if let Some((text, lower)) = &note.inline_text {
                s.text_bytes += text.capacity();
                s.lower_bytes += lower.capacity();
            }
            s.bloom_bytes += std::mem::size_of::<TextBloom>();
            s.path_bytes += note.path.capacity()
                + note.key.capacity()
                + note.name.capacity()
                + note.bare.capacity()
                + note.title.as_ref().map_or(0, String::capacity);
            s.links_count += note.links.len();
            s.links_bytes += note.links.capacity() * std::mem::size_of::<Link>()
                + note.link_keys.capacity() * std::mem::size_of::<String>()
                + note.links.iter().map(|l| l.target.capacity() + l.fragment.capacity() + l.section.capacity() + l.text.capacity() + l.snippet.capacity() * 2).sum::<usize>()
                + note.link_keys.iter().map(String::capacity).sum::<usize>();
            s.anchors_count += note.anchors.len();
            s.anchors_bytes += note.anchors.capacity() * std::mem::size_of::<Anchor>()
                + note.anchors.iter().map(|a| a.id.capacity() + a.label.capacity() * 2 + a.heading.as_ref().map_or(0, String::capacity)).sum::<usize>()
                + note.html_anchors.heap_bytes()
                + note.heading_anchors.heap_bytes()
                + note.footnote_ref_counts.len() * std::mem::size_of::<u32>();
        }
        s
    }

    pub fn get(&self, path: &str) -> Option<&Note> {
        self.notes.get(&path_key(path)).map(Arc::as_ref)
    }

    pub fn backlinks(&self, file: &str) -> Vec<(&Note, &Link)> {
        let key = path_key(file);
        let mut out = Vec::new();
        for note in self.notes.values() {
            if note.key == key {
                continue;
            }
            for (link, k) in note.links.iter().zip(&note.link_keys) {
                if *k == key {
                    out.push((note.as_ref(), link));
                }
            }
        }
        out
    }

    /// Scores of the notes holding every term; only those that can be among
    /// the first `max_notes` (the score at that place or higher) are listed,
    /// for the caller to order by name as JavaScript does.
    pub fn rank(&self, terms: &[String], max_notes: usize) -> (usize, Vec<(&Note, u32)>) {
        let mut ranked: Vec<(&Note, u32)> = self
            .notes
            .par_values()
            .filter(|n| n.may_match(terms))
            .filter_map(|n| {
                let (_, lower) = n.load_text_and_lower()?;
                rank(&n.bare, &lower, terms).map(|s| (n.as_ref(), s))
            })
            .collect();
        let total = ranked.len();
        if max_notes == 0 {
            return (total, Vec::new());
        }
        if total > max_notes {
            let mut scores: Vec<u32> = ranked.iter().map(|r| r.1).collect();
            let (_, &mut threshold, _) = scores.select_nth_unstable_by(max_notes - 1, |a, b| b.cmp(a));
            ranked.retain(|r| r.1 >= threshold);
        }
        (total, ranked)
    }

    pub fn hits(&self, paths: &[String], terms: &[String], max_hits: usize) -> Vec<Option<(&Note, Found)>> {
        paths
            .par_iter()
            .map(|p| {
                let note = self.get(p)?;
                let (text, lower) = note.load_text_and_lower()?;
                search_note(&note.name, &text, &lower, terms, max_hits).map(|f| (note, f))
            })
            .collect()
    }
}

/// read_note_with for many notes at once, in parallel, in their order;
/// `known` gives the `(mtime, size)` a note was read at, to keep it when unchanged.
pub fn load_notes(
    paths: &[String],
    known: impl Fn(&str) -> Option<(f64, u64)> + Sync,
    fresh: bool,
    links: bool,
) -> Vec<Loaded> {
    paths
        .par_iter()
        .map(|p| read_note_with(p, fresh, known(p).map(|(m, s)| (m, Some(s))), links))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_char_cjk_bloom_skips_non_matching_notes_and_reports_3000_note_size() {
        let mut store = Store::default();
        let filler_chars = [
            '甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸', '子', '丑', '寅', '卯', '辰', '巳',
            '午', '未', '申', '酉', '戌', '亥', '山', '川', '湖', '海', '风', '雨', '雷', '电', '春', '夏',
            '秋', '冬', '东', '南', '西', '北', '中', '华', '数', '学', '物', '理', '化', '生', '地', '历',
            '史', '哲', '文', '艺', '音', '乐', '美', '术', '体', '育', '工', '程', '计', '算', '网', '络',
            '数', '据', '算', '法', '模', '型', '系', '统', '架', '构', '性', '能', '测', '试', '验', '证',
            '分', '析', '综', '合', '推', '导', '证', '明', '定', '理', '公', '式', '矩', '阵', '向', '量',
            '空', '间', '拓', '扑', '概', '率', '统', '计', '信', '息', '编', '码', '优', '化', '控', '制',
        ];
        for i in 0..3000usize {
            let mut body = format!("# Note {i}\n\nParagraph {i}: ");
            for k in 0..100usize {
                body.push(filler_chars[(i * 7 + k) % filler_chars.len()]);
            }
            if i < 10 {
                body.push_str(" 熵增 ");
            }
            let path = format!("lib/note_{i:04}.md");
            let note = Note::searchable(&path, 0.0, body);
            store.notes.insert(note.key.clone(), Arc::new(note));
        }
        let stats = store.mem_stats();
        assert_eq!(stats.bloom_bytes, 3000 * 192);
        let term = vec!["熵".to_string()];
        let candidates = store.notes.values().filter(|n| n.may_match(&term)).count();
        assert!(
            (10..150).contains(&candidates),
            "1-char CJK bloom must filter out non-matching notes: candidates={candidates}/3000 bloom_bytes={}",
            stats.bloom_bytes
        );
        let (total, ranked) = store.rank(&term, 50);
        assert_eq!(total, 10);
        assert_eq!(ranked.len(), 10);
    }

    #[test]
    fn mem_stats_counts_heading_anchor_set_and_footnote_counts() {
        let mut store = Store::default();
        let note = Note::new("lib/fn.md", 0.0, "## Alpha ![Pic](p.png)\n\nBody^[one].\n".to_string());
        assert!(note.has_anchor("alpha"));
        assert!(note.has_anchor("alpha-pic"));
        assert!(note.has_anchor("fn1"));
        assert!(note.has_anchor("fnref1"));
        assert!(!note.has_anchor("fn2"));
        assert!(!note.has_anchor("fn-missing"));
        let extra = note.heading_anchors.heap_bytes() + note.footnote_ref_counts.len() * std::mem::size_of::<u32>();
        let base_anchors = note.anchors.capacity() * std::mem::size_of::<Anchor>()
            + note.anchors.iter().map(|a| a.id.capacity() + a.label.capacity() * 2 + a.heading.as_ref().map_or(0, String::capacity)).sum::<usize>();
        assert!(extra > 0);
        store.notes.insert(note.key.clone(), Arc::new(note));
        assert_eq!(store.mem_stats().anchors_bytes, base_anchors + extra);
    }

    #[test]
    fn non_utf8_and_nul_files_are_rejected_strictly() {
        let dir = std::env::temp_dir().join(format!("marklore-strict-utf8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // GBK bytes for "中文" (0xD6, 0xD0, 0xCE, 0xC4) — invalid UTF-8.
        let gbk_path = dir.join("gbk.md");
        std::fs::write(&gbk_path, b"# Title\n\n\xD6\xD0\xCE\xC4\n").unwrap();
        let gbk_loaded = read_note_with(&gbk_path.to_string_lossy(), true, None, true);
        assert!(matches!(gbk_loaded, Loaded::Remove(_)), "GBK file should be rejected");

        // Valid ASCII prefix containing a NUL byte (binary).
        let nul_path = dir.join("binary.md");
        std::fs::write(&nul_path, b"hello\0world").unwrap();
        let nul_loaded = read_note_with(&nul_path.to_string_lossy(), true, None, true);
        assert!(matches!(nul_loaded, Loaded::Remove(_)), "NUL binary file should be rejected");

        // Valid UTF-8 indexed first, then overwritten with GBK/NUL -> load_text_and_lower returns None.
        let ok_path = dir.join("ok.md");
        std::fs::write(&ok_path, "# Ok\n\nValid UTF-8\n").unwrap();
        let Loaded::Put(_, note) = read_note_with(&ok_path.to_string_lossy(), true, None, false) else {
            panic!("valid UTF-8 should load");
        };
        assert!(note.load_text_and_lower().is_some());
        std::fs::write(&ok_path, b"hello\0world").unwrap();
        assert!(note.load_text_and_lower().is_none());
        std::fs::write(&ok_path, b"\xD6\xD0\xCE\xC4").unwrap();
        assert!(note.load_text_and_lower().is_none());

        let samples = include!("../../marklore-core/tests/fixtures/rules/note-bytes.rs");
        for (name, bytes, expected) in samples {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            let loaded = read_note_with(&p.to_string_lossy(), true, None, true);
            match expected {
                Some((_, want, _)) => {
                    let Loaded::Put(_, n) = loaded else { panic!("{name} should load") };
                    assert_eq!(n.load_text_and_lower().unwrap().0.as_ref(), *want, "{name}");
                }
                None => assert!(matches!(loaded, Loaded::Remove(_)), "{name} should be rejected"),
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_and_memory_results_match_for_ascii_cjk_and_multichar() {
        let dir = std::env::temp_dir().join(format!("marklore-query-parity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let samples = [
            ("a.md", "# Alpha\n\nSingle x and 熵 and 法学。\n"),
            ("b.md", "# Beta\n\nLinear algebra 线性代数 and x-axis.\n"),
            ("c.md", "# 熵.md\n\nOnly filename has 熵; body has 图论。\n"),
        ];
        let mut mem_store = Store::default();
        let mut disk_loaded = Vec::new();
        for (name, body) in samples {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            let path_s = path.to_string_lossy().to_string();
            let mem_note = Note::new(&path_s, 0.0, body.to_string());
            mem_store.notes.insert(mem_note.key.clone(), Arc::new(mem_note));
            disk_loaded.push(read_note_with(&path_s, true, None, false));
        }
        let mut disk_store = Store::default();
        disk_store.apply(disk_loaded);

        for q in ["x", "熵", "法", "图论", "linear", "线性代数", "x 熵"] {
            let m = crate::query::search_notes(&mem_store, q, 50, 4, str::cmp);
            let d = crate::query::search_notes(&disk_store, q, 50, 4, str::cmp);
            assert_eq!(d, m, "mismatch for query {q:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
