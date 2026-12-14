//! OpenType/TrueType binary table reader, writer, and on-demand font
//! preparation (renaming to Marklore family names, scaling `unitsPerEm` for
//! Literata `size-adjust: 92%`, and expanding 25-unit variable weight
//! instances for DirectWrite), matching Electron `desktop/font-sfnt.mjs`.

use std::collections::{BTreeMap, BTreeSet};

use crate::font_catalog::{LITERATA_SIZE_ADJUST, font_file};

pub(crate) fn u16_be(buf: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([buf[at], buf[at + 1]])
}

pub(crate) fn i16_be(buf: &[u8], at: usize) -> i16 {
    i16::from_be_bytes([buf[at], buf[at + 1]])
}

pub(crate) fn u32_be(buf: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
}

pub(crate) fn write_u16_be(buf: &mut [u8], at: usize, val: u16) {
    buf[at..at + 2].copy_from_slice(&val.to_be_bytes());
}

pub(crate) fn write_u32_be(buf: &mut [u8], at: usize, val: u32) {
    buf[at..at + 4].copy_from_slice(&val.to_be_bytes());
}

pub(crate) fn write_i32_be(buf: &mut [u8], at: usize, val: i32) {
    buf[at..at + 4].copy_from_slice(&val.to_be_bytes());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRecord {
    pub checksum: u32,
    pub offset: usize,
    pub length: usize,
}

/// Offsets of the faces in a font file: `[0]` for a single font, or each face
/// in a TrueType collection (`ttcf`).
pub fn face_offsets(head: &[u8]) -> Vec<usize> {
    if head.len() >= 12 && &head[0..4] == b"ttcf" {
        let count = (u32_be(head, 8) as usize).min(64);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let at = 12 + 4 * i;
            if at + 4 > head.len() {
                break;
            }
            out.push(u32_be(head, at) as usize);
        }
        return out;
    }
    vec![0]
}

pub fn directory_size(head: &[u8], offset: usize) -> Option<usize> {
    if head.len() < offset + 12 {
        return None;
    }
    let count = u16_be(head, offset + 4) as usize;
    Some(12 + 16 * count)
}

pub fn table_directory(buf: &[u8], offset: usize) -> BTreeMap<[u8; 4], TableRecord> {
    let mut tables = BTreeMap::new();
    if buf.len() < offset + 12 {
        return tables;
    }
    let count = u16_be(buf, offset + 4) as usize;
    for i in 0..count {
        let at = offset + 12 + 16 * i;
        if at + 16 > buf.len() {
            break;
        }
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&buf[at..at + 4]);
        tables.insert(
            tag,
            TableRecord {
                checksum: u32_be(buf, at + 4),
                offset: u32_be(buf, at + 8) as usize,
                length: u32_be(buf, at + 12) as usize,
            },
        );
    }
    tables
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn encode_utf16_be(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_be_bytes());
    }
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameInfo {
    pub family: String,
    pub zh: String,
    pub all: BTreeSet<String>,
}

/// Family names of a face from its `name` table (`family`: ID 16 else ID 1 in
/// English; `zh`: simplified/traditional Chinese name).
pub fn read_names(name: &[u8]) -> NameInfo {
    let mut out = NameInfo::default();
    if name.len() < 6 {
        return out;
    }
    let count = u16_be(name, 2) as usize;
    let strings = u16_be(name, 4) as usize;
    let mut found: BTreeMap<(u16, &'static str), String> = BTreeMap::new();
    for i in 0..count {
        let at = 6 + 12 * i;
        if at + 12 > name.len() {
            break;
        }
        let platform = u16_be(name, at);
        let encoding = u16_be(name, at + 2);
        let language = u16_be(name, at + 4);
        let id = u16_be(name, at + 6);
        let length = u16_be(name, at + 8) as usize;
        let start = strings.saturating_add(u16_be(name, at + 10) as usize);
        if id != 1 && id != 16 {
            continue;
        }
        if start.saturating_add(length) > name.len() {
            continue;
        }
        let raw = &name[start..start + length];
        let text = if platform == 3 || platform == 0 {
            decode_utf16_be(raw)
        } else if platform == 1 && encoding == 0 {
            raw.iter().map(|&b| b as char).collect()
        } else {
            continue;
        };
        let text = text.replace('\0', "").trim().to_string();
        if text.is_empty() {
            continue;
        }
        out.all.insert(text.clone());
        let lang = if platform == 3 {
            match language {
                0x0409 => "en",
                0x0804 => "zh",
                0x0404 | 0x0c04 => "zht",
                _ => "other",
            }
        } else if platform == 1 && language == 0 {
            "en"
        } else {
            "other"
        };
        found.entry((id, lang)).or_insert(text);
    }
    out.family = found
        .get(&(16, "en"))
        .or_else(|| found.get(&(1, "en")))
        .or_else(|| found.get(&(16, "other")))
        .or_else(|| found.get(&(1, "other")))
        .cloned()
        .unwrap_or_default();
    out.zh = found
        .get(&(16, "zh"))
        .or_else(|| found.get(&(1, "zh")))
        .or_else(|| found.get(&(16, "zht")))
        .or_else(|| found.get(&(1, "zht")))
        .cloned()
        .unwrap_or_default();
    if out.family.is_empty() {
        out.family = out.zh.clone();
    }
    out
}

#[derive(Clone, Debug)]
enum CmapData {
    None,
    Format12 {
        bytes: Vec<u8>,
        groups_offset: usize,
        groups: usize,
    },
    Format4 {
        bytes: Vec<u8>,
        segments: usize,
        ends: usize,
        starts: usize,
        deltas: usize,
        ranges: usize,
    },
}

#[derive(Clone, Debug)]
pub struct CmapTable {
    pub symbol: bool,
    data: CmapData,
}

impl CmapTable {
    pub fn glyph(&self, cp: u32) -> u16 {
        match &self.data {
            CmapData::None => 0,
            CmapData::Format12 { bytes, groups_offset, groups } => {
                if *groups == 0 {
                    return 0;
                }
                let mut lo = 0isize;
                let mut hi = (*groups as isize) - 1;
                while lo <= hi {
                    let mid = (lo + hi) >> 1;
                    let at = groups_offset + 12 * (mid as usize);
                    let start = u32_be(bytes, at);
                    let end = u32_be(bytes, at + 4);
                    if cp < start {
                        hi = mid - 1;
                    } else if cp > end {
                        lo = mid + 1;
                    } else {
                        return (u32_be(bytes, at + 8).wrapping_add(cp - start)) as u16;
                    }
                }
                0
            }
            CmapData::Format4 { bytes, segments, ends, starts, deltas, ranges } => {
                if cp > 0xffff || *segments == 0 {
                    return 0;
                }
                let cp16 = cp as u16;
                let mut lo = 0usize;
                let mut hi = segments - 1;
                while lo < hi {
                    let mid = (lo + hi) >> 1;
                    if u16_be(bytes, ends + 2 * mid) < cp16 {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let start = u16_be(bytes, starts + 2 * lo);
                let end = u16_be(bytes, ends + 2 * lo);
                if cp16 < start || cp16 > end {
                    return 0;
                }
                let delta = u16_be(bytes, deltas + 2 * lo);
                let range = u16_be(bytes, ranges + 2 * lo);
                if range == 0 {
                    return cp16.wrapping_add(delta);
                }
                let at = ranges + 2 * lo + (range as usize) + 2 * ((cp16 - start) as usize);
                if at + 2 > bytes.len() {
                    return 0;
                }
                let g = u16_be(bytes, at);
                if g != 0 { g.wrapping_add(delta) } else { 0 }
            }
        }
    }
}

pub fn read_cmap(cmap: &[u8]) -> CmapTable {
    let none = CmapTable { symbol: false, data: CmapData::None };
    if cmap.len() < 4 {
        return none;
    }
    let count = u16_be(cmap, 2) as usize;
    let mut subtables = Vec::new();
    for i in 0..count {
        let at = 4 + 8 * i;
        if at + 8 > cmap.len() {
            break;
        }
        let platform = u16_be(cmap, at);
        let encoding = u16_be(cmap, at + 2);
        let offset = u32_be(cmap, at + 4) as usize;
        if offset + 2 > cmap.len() {
            continue;
        }
        let format = u16_be(cmap, offset);
        subtables.push((platform, encoding, offset, format));
    }
    let symbol = subtables.iter().any(|&(p, e, _, _)| p == 3 && e == 0);
    let rank = |&(p, e, _, fmt): &(u16, u16, usize, u16)| -> u8 {
        if fmt == 12 && ((p == 3 && e == 10) || p == 0) {
            0
        } else if fmt == 4 && ((p == 3 && (e == 1 || e == 0)) || p == 0) {
            1
        } else {
            9
        }
    };
    let Some(&(_, _, o, fmt)) = subtables
        .iter()
        .filter(|s| rank(s) < 9)
        .min_by_key(|s| rank(s))
    else {
        return CmapTable { symbol, data: CmapData::None };
    };
    if fmt == 12 {
        if o + 16 > cmap.len() {
            return CmapTable { symbol, data: CmapData::None };
        }
        let groups = (u32_be(cmap, o + 12) as usize).min((cmap.len() - o - 16) / 12);
        return CmapTable {
            symbol,
            data: CmapData::Format12 {
                bytes: cmap.to_vec(),
                groups_offset: o + 16,
                groups,
            },
        };
    }
    if o + 14 > cmap.len() {
        return CmapTable { symbol, data: CmapData::None };
    }
    let seg_count_x2 = u16_be(cmap, o + 6) as usize;
    let segments = seg_count_x2 / 2;
    let ends = o + 14;
    let starts = ends + 2 * segments + 2;
    let deltas = starts + 2 * segments;
    let ranges = deltas + 2 * segments;
    if ranges + 2 * segments > cmap.len() {
        return CmapTable { symbol, data: CmapData::None };
    }
    CmapTable {
        symbol,
        data: CmapData::Format4 {
            bytes: cmap.to_vec(),
            segments,
            ends,
            starts,
            deltas,
            ranges,
        },
    }
}

pub fn table_checksum(buf: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in buf.chunks(4) {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
    }
    sum
}

/// Builds an sfnt file from `tables`, sorted by 4-byte tag, computing table
/// checksums and `head.checkSumAdjustment`.
pub fn build_font(tables: &BTreeMap<[u8; 4], Vec<u8>>, flavor: u32) -> Vec<u8> {
    let count = tables.len();
    let mut power = 1usize;
    let mut log = 0u16;
    while power * 2 <= count {
        power *= 2;
        log += 1;
    }
    let header_len = 12 + 16 * count;
    let mut out = vec![0u8; header_len];
    write_u32_be(&mut out, 0, flavor);
    write_u16_be(&mut out, 4, count as u16);
    write_u16_be(&mut out, 6, (power * 16) as u16);
    write_u16_be(&mut out, 8, log);
    write_u16_be(&mut out, 10, ((count * 16).saturating_sub(power * 16)) as u16);

    let mut head_offset = None;
    let mut offset = header_len;
    for (i, (&tag, data)) in tables.iter().enumerate() {
        let at = 12 + 16 * i;
        out[at..at + 4].copy_from_slice(&tag);
        let mut data_copy;
        let slice: &[u8] = if tag == *b"head" && data.len() >= 12 {
            data_copy = data.clone();
            write_u32_be(&mut data_copy, 8, 0);
            head_offset = Some(offset);
            &data_copy
        } else {
            data
        };
        write_u32_be(&mut out, at + 4, table_checksum(slice));
        write_u32_be(&mut out, at + 8, offset as u32);
        write_u32_be(&mut out, at + 12, slice.len() as u32);
        out.extend_from_slice(slice);
        let pad = (4 - (slice.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);
        offset += slice.len() + pad;
    }
    if let Some(off) = head_offset {
        let total = table_checksum(&out);
        write_u32_be(&mut out, off + 8, 0xb1b0_afba_u32.wrapping_sub(total));
    }
    out
}

#[derive(Clone)]
struct NameEntry {
    platform: u16,
    encoding: u16,
    language: u16,
    name_id: u16,
    bytes: Vec<u8>,
}

fn parse_name_entries(name: &[u8]) -> Option<Vec<NameEntry>> {
    if name.len() < 6 {
        return None;
    }
    let count = u16_be(name, 2) as usize;
    let storage = u16_be(name, 4) as usize;
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let at = 6 + 12 * i;
        if at + 12 > name.len() {
            break;
        }
        let len = u16_be(name, at + 8) as usize;
        let off = storage.saturating_add(u16_be(name, at + 10) as usize);
        if off.saturating_add(len) > name.len() {
            continue;
        }
        entries.push(NameEntry {
            platform: u16_be(name, at),
            encoding: u16_be(name, at + 2),
            language: u16_be(name, at + 4),
            name_id: u16_be(name, at + 6),
            bytes: name[off..off + len].to_vec(),
        });
    }
    Some(entries)
}

fn build_name_table(mut entries: Vec<NameEntry>) -> Vec<u8> {
    entries.sort_by_key(|e| (e.platform, e.encoding, e.language, e.name_id));
    let storage = 6 + 12 * entries.len();
    let mut out = vec![0u8; storage];
    write_u16_be(&mut out, 0, 0);
    write_u16_be(&mut out, 2, entries.len() as u16);
    write_u16_be(&mut out, 4, storage as u16);
    let mut string_buf = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let at = 6 + 12 * i;
        write_u16_be(&mut out, at, e.platform);
        write_u16_be(&mut out, at + 2, e.encoding);
        write_u16_be(&mut out, at + 4, e.language);
        write_u16_be(&mut out, at + 6, e.name_id);
        write_u16_be(&mut out, at + 8, e.bytes.len() as u16);
        write_u16_be(&mut out, at + 10, string_buf.len() as u16);
        string_buf.extend_from_slice(&e.bytes);
    }
    out.extend_from_slice(&string_buf);
    out
}

fn weight_instance_label(w: u16, italic: bool) -> String {
    let base = match w {
        100 => "Thin",
        200 => "ExtraLight",
        300 => "Light",
        400 => "Regular",
        500 => "Medium",
        600 => "SemiBold",
        700 => "Bold",
        800 => "ExtraBold",
        900 => "Black",
        _ => return if italic { format!("Weight {w} Italic") } else { format!("Weight {w}") },
    };
    if italic {
        if base == "Regular" { "Italic".into() } else { format!("{base} Italic") }
    } else {
        base.into()
    }
}

fn expand_fvar_instances(
    fvar: &[u8],
    names: &mut Vec<NameEntry>,
    family: &str,
    italic: bool,
    min_w: u16,
    max_w: u16,
) -> Option<Vec<u8>> {
    if fvar.len() < 16 {
        return None;
    }
    let axes_offset = u16_be(fvar, 4) as usize;
    let axis_count = u16_be(fvar, 8) as usize;
    let axis_size = u16_be(fvar, 10) as usize;
    let inst_size = u16_be(fvar, 14) as usize;
    if axis_count == 0 || axes_offset + axis_count * axis_size > fvar.len() {
        return None;
    }
    let mut wght_ix = None;
    let mut defaults = Vec::with_capacity(axis_count);
    for i in 0..axis_count {
        let a = axes_offset + i * axis_size;
        if &fvar[a..a + 4] == b"wght" {
            wght_ix = Some(i);
        }
        let def_fixed = i32::from_be_bytes([fvar[a + 8], fvar[a + 9], fvar[a + 10], fvar[a + 11]]);
        defaults.push(def_fixed);
    }
    let wght_ix = wght_ix?;
    let has_ps_name = inst_size >= 4 + axis_count * 4 + 2;
    let new_inst_size = 4 + axis_count * 4 + if has_ps_name { 2 } else { 0 };
    let steps: Vec<u16> = (min_w..=max_w).step_by(25).collect();

    let mut next_name_id = names
        .iter()
        .map(|e| e.name_id)
        .max()
        .unwrap_or(255)
        .max(255)
        + 1;
    let ps_prefix: String = family.chars().filter(|c| !c.is_whitespace()).collect();

    let header_and_axes = &fvar[..axes_offset + axis_count * axis_size];
    let mut out = Vec::with_capacity(header_and_axes.len() + steps.len() * new_inst_size);
    out.extend_from_slice(header_and_axes);
    write_u16_be(&mut out, 12, steps.len() as u16);
    write_u16_be(&mut out, 14, new_inst_size as u16);

    for w in steps {
        let sub_id = next_name_id;
        next_name_id = next_name_id.saturating_add(1);
        let label = weight_instance_label(w, italic);
        names.push(NameEntry {
            platform: 3,
            encoding: 1,
            language: 0x0409,
            name_id: sub_id,
            bytes: encode_utf16_be(&label),
        });
        let mut rec = vec![0u8; new_inst_size];
        write_u16_be(&mut rec, 0, sub_id);
        write_u16_be(&mut rec, 2, 0);
        for (ax, &def_fixed) in defaults.iter().enumerate() {
            let val_fixed = if ax == wght_ix { (w as i32) << 16 } else { def_fixed };
            write_i32_be(&mut rec, 4 + 4 * ax, val_fixed);
        }
        if has_ps_name {
            let ps_id = next_name_id;
            next_name_id = next_name_id.saturating_add(1);
            let ps = format!("{ps_prefix}-{}", label.replace(' ', ""));
            names.push(NameEntry {
                platform: 3,
                encoding: 1,
                language: 0x0409,
                name_id: ps_id,
                bytes: encode_utf16_be(&ps),
            });
            write_u16_be(&mut rec, 4 + 4 * axis_count, ps_id);
        }
        out.extend_from_slice(&rec);
    }
    Some(out)
}

/// Prepares a verified downloaded TTF in memory for GPUI/DirectWrite:
/// renames family IDs to the catalog's `Marklore ...` name, scales Literata's
/// `head.unitsPerEm` to match `size-adjust: 92%`, and expands variable `wght`
/// named instances every 25 units for DirectWrite weight matching.
pub fn prepare_downloaded_font(id: &str, raw: &[u8]) -> Vec<u8> {
    let Some(spec) = font_file(id) else {
        return raw.to_vec();
    };
    if raw.len() < 12 {
        return raw.to_vec();
    }
    let dir = table_directory(raw, 0);
    if !dir.contains_key(b"head") || !dir.contains_key(b"name") {
        return raw.to_vec();
    }
    let flavor = u32_be(raw, 0);
    let mut tables = BTreeMap::new();
    for (&tag, rec) in &dir {
        if rec.offset.saturating_add(rec.length) <= raw.len() {
            tables.insert(tag, raw[rec.offset..rec.offset + rec.length].to_vec());
        }
    }

    let Some(mut names) = tables.get(b"name").and_then(|n| parse_name_entries(n)) else {
        return raw.to_vec();
    };
    names.retain(|e| !matches!(e.name_id, 1 | 2 | 16 | 17));
    let style_name = if spec.italic { "Italic" } else { "Regular" };
    for (name_id, text) in [
        (1u16, spec.family),
        (16, spec.family),
        (2, style_name),
        (17, style_name),
    ] {
        names.push(NameEntry {
            platform: 3,
            encoding: 1,
            language: 0x0409,
            name_id,
            bytes: encode_utf16_be(text),
        });
    }

    if matches!(id, "literata" | "literata-italic")
        && let Some(head) = tables.get_mut(b"head")
        && head.len() >= 20
    {
        let upem = u16_be(head, 18);
        if upem > 0 {
            let scaled = ((upem as f64) / f64::from(LITERATA_SIZE_ADJUST)).round() as u16;
            write_u16_be(head, 18, scaled);
        }
    }

    let range = match id {
        "literata" | "literata-italic" => Some((300u16, 800u16)),
        "noto-serif-sc" => Some((200, 900)),
        "noto-sans-sc" => Some((100, 900)),
        _ => None,
    };
    if let Some((min_w, max_w)) = range
        && let Some(fvar) = tables.get(b"fvar")
        && let Some(expanded) = expand_fvar_instances(fvar, &mut names, spec.family, spec.italic, min_w, max_w)
    {
        tables.insert(*b"fvar", expanded);
    }

    tables.insert(*b"name", build_name_table(names));
    build_font(&tables, flavor)
}

#[cfg(test)]
pub(crate) fn test_make_minimal_ttf(family: &str, upem: u16, with_fvar: bool) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    write_u32_be(&mut head, 0, 0x0001_0000);
    write_u16_be(&mut head, 18, upem);
    let mut tables = BTreeMap::new();
    tables.insert(*b"head", head);
    let names = vec![
        NameEntry { platform: 3, encoding: 1, language: 0x0409, name_id: 1, bytes: encode_utf16_be(family) },
        NameEntry { platform: 3, encoding: 1, language: 0x0409, name_id: 2, bytes: encode_utf16_be("Regular") },
    ];
    tables.insert(*b"name", build_name_table(names));
    if with_fvar {
        let mut fvar = vec![0u8; 16 + 20 + 12];
        write_u32_be(&mut fvar, 0, 0x0001_0000);
        write_u16_be(&mut fvar, 4, 16);
        write_u16_be(&mut fvar, 6, 2);
        write_u16_be(&mut fvar, 8, 1);
        write_u16_be(&mut fvar, 10, 20);
        write_u16_be(&mut fvar, 12, 1);
        write_u16_be(&mut fvar, 14, 12);
        fvar[16..20].copy_from_slice(b"wght");
        write_i32_be(&mut fvar, 20, 200 << 16);
        write_i32_be(&mut fvar, 24, 400 << 16);
        write_i32_be(&mut fvar, 28, 900 << 16);
        write_u16_be(&mut fvar, 32, 256);
        write_u16_be(&mut fvar, 36, 256);
        write_i32_be(&mut fvar, 40, 400 << 16);
        tables.insert(*b"fvar", fvar);
    }
    build_font(&tables, 0x0001_0000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_downloaded_font_renames_scales_literata_and_expands_instances() {
        let raw_lit = test_make_minimal_ttf("Literata", 1000, true);
        let lit = prepare_downloaded_font("literata", &raw_lit);
        let dir = table_directory(&lit, 0);
        let head = &lit[dir[b"head"].offset..dir[b"head"].offset + dir[b"head"].length];
        assert_eq!(u16_be(head, 18), 1087);
        let name = &lit[dir[b"name"].offset..dir[b"name"].offset + dir[b"name"].length];
        assert_eq!(read_names(name).family, "Marklore Literata");
        let fvar = &lit[dir[b"fvar"].offset..dir[b"fvar"].offset + dir[b"fvar"].length];
        // 300..=800 step 25 = 21 instances.
        assert_eq!(u16_be(fvar, 12), 21);
        assert_eq!(table_checksum(&lit), 0xb1b0_afba);

        let raw_sc = test_make_minimal_ttf("Noto Serif SC ExtraLight", 1000, true);
        let sc = prepare_downloaded_font("noto-serif-sc", &raw_sc);
        let sc_dir = table_directory(&sc, 0);
        let sc_head = &sc[sc_dir[b"head"].offset..sc_dir[b"head"].offset + sc_dir[b"head"].length];
        assert_eq!(u16_be(sc_head, 18), 1000);
        let sc_name = &sc[sc_dir[b"name"].offset..sc_dir[b"name"].offset + sc_dir[b"name"].length];
        assert_eq!(read_names(sc_name).family, "Marklore Serif SC");
        let sc_fvar = &sc[sc_dir[b"fvar"].offset..sc_dir[b"fvar"].offset + sc_dir[b"fvar"].length];
        // 200..=900 step 25 = 29 instances.
        assert_eq!(u16_be(sc_fvar, 12), 29);
    }

    #[test]
    fn cmap_format_4_and_12_look_up_codepoints() {
        // Minimal format 4 cmap: one segment 'A'..'C' -> delta +10 (glyphs 75..77), plus 0xFFFF sentinel.
        let mut cmap4 = vec![0u8; 4 + 8 + 14 + 2 * 2 + 2 + 2 * 2 * 3];
        write_u16_be(&mut cmap4, 2, 1);
        write_u16_be(&mut cmap4, 4, 3);
        write_u16_be(&mut cmap4, 6, 1);
        write_u32_be(&mut cmap4, 8, 12);
        let o = 12usize;
        write_u16_be(&mut cmap4, o, 4);
        write_u16_be(&mut cmap4, o + 6, 4); // segCountX2 = 4 (2 segments)
        write_u16_be(&mut cmap4, o + 14, 'C' as u16);
        write_u16_be(&mut cmap4, o + 16, 0xffff);
        write_u16_be(&mut cmap4, o + 20, 'A' as u16);
        write_u16_be(&mut cmap4, o + 22, 0xffff);
        write_u16_be(&mut cmap4, o + 24, 10);
        write_u16_be(&mut cmap4, o + 26, 1);
        let parsed4 = read_cmap(&cmap4);
        assert!(!parsed4.symbol);
        assert_eq!(parsed4.glyph('A' as u32), 75);
        assert_eq!(parsed4.glyph('C' as u32), 77);
        assert_eq!(parsed4.glyph('D' as u32), 0);

        // Minimal format 12 cmap: U+20000..=U+20002 -> glyph 500..502.
        let mut cmap12 = vec![0u8; 4 + 8 + 16 + 12];
        write_u16_be(&mut cmap12, 2, 1);
        write_u16_be(&mut cmap12, 4, 3);
        write_u16_be(&mut cmap12, 6, 10);
        write_u32_be(&mut cmap12, 8, 12);
        write_u16_be(&mut cmap12, 12, 12);
        write_u32_be(&mut cmap12, 24, 1);
        write_u32_be(&mut cmap12, 28, 0x20000);
        write_u32_be(&mut cmap12, 32, 0x20002);
        write_u32_be(&mut cmap12, 36, 500);
        let parsed12 = read_cmap(&cmap12);
        assert_eq!(parsed12.glyph(0x20001), 501);
        assert_eq!(parsed12.glyph(0x20003), 0);
    }
}
