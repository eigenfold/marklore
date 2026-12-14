//! TrueType (`glyf`/`loca`) subsetter for standalone HTML/PDF export, matching
//! Electron `desktop/font-subset.mjs`. Keeps only glyphs reachable from the
//! note's characters through `cmap`, `GSUB` (types 1–4 / 7), and composite
//! glyphs, plus matching `gvar` variation records when present.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::font_sfnt::{
    build_font, i16_be, read_cmap, table_directory, u16_be, u32_be, write_u16_be, write_u32_be,
};

const DROP_TABLES: &[[u8; 4]] = &[*b"DSIG", *b"vhea", *b"vmtx", *b"VVAR", *b"hdmx", *b"LTSH", *b"VDMX"];

fn read_loca(loca: &[u8], num_glyphs: usize, short: bool) -> Option<Vec<usize>> {
    let need = (num_glyphs + 1) * if short { 2 } else { 4 };
    if loca.len() < need {
        return None;
    }
    let mut out = Vec::with_capacity(num_glyphs + 1);
    for i in 0..=num_glyphs {
        let off = if short {
            (u16_be(loca, i * 2) as usize) * 2
        } else {
            u32_be(loca, i * 4) as usize
        };
        out.push(off);
    }
    Some(out)
}

fn read_coverage(gsub: &[u8], off: usize) -> Vec<u16> {
    if off + 4 > gsub.len() {
        return Vec::new();
    }
    let fmt = u16_be(gsub, off);
    let count = u16_be(gsub, off + 2) as usize;
    let mut gids = Vec::new();
    match fmt {
        1 => {
            if off + 4 + count * 2 <= gsub.len() {
                for i in 0..count {
                    gids.push(u16_be(gsub, off + 4 + i * 2));
                }
            }
        }
        2 => {
            if off + 4 + count * 6 <= gsub.len() {
                for i in 0..count {
                    let rec = off + 4 + i * 6;
                    let start = u16_be(gsub, rec);
                    let end = u16_be(gsub, rec + 2);
                    for g in start..=end {
                        gids.push(g);
                    }
                }
            }
        }
        _ => {}
    }
    gids
}

fn apply_gsub_subtable(gsub: &[u8], ltype: u16, sub: usize, keep: &mut BTreeSet<u16>, num_glyphs: usize) -> bool {
    if sub + 4 > gsub.len() {
        return false;
    }
    let fmt = u16_be(gsub, sub);
    let mut changed = false;
    let add = |g: u16, set: &mut BTreeSet<u16>, chg: &mut bool| {
        if (g as usize) < num_glyphs && set.insert(g) {
            *chg = true;
        }
    };
    match ltype {
        1 => {
            if sub + 6 > gsub.len() {
                return false;
            }
            let cov = sub + u16_be(gsub, sub + 2) as usize;
            let glyphs = read_coverage(gsub, cov);
            if fmt == 1 {
                let delta = i16_be(gsub, sub + 4) as i32;
                for g in glyphs {
                    if keep.contains(&g) {
                        add(((g as i32 + delta) & 0xffff) as u16, keep, &mut changed);
                    }
                }
            } else if fmt == 2 {
                let n = (u16_be(gsub, sub + 4) as usize).min(glyphs.len());
                if sub + 6 + n * 2 <= gsub.len() {
                    for (i, &g) in glyphs[..n].iter().enumerate() {
                        if keep.contains(&g) {
                            add(u16_be(gsub, sub + 6 + i * 2), keep, &mut changed);
                        }
                    }
                }
            }
        }
        2 | 3 if fmt == 1 => {
            if sub + 6 > gsub.len() {
                return false;
            }
            let cov = sub + u16_be(gsub, sub + 2) as usize;
            let glyphs = read_coverage(gsub, cov);
            let n = (u16_be(gsub, sub + 4) as usize).min(glyphs.len());
            if sub + 6 + n * 2 <= gsub.len() {
                for (i, &g) in glyphs[..n].iter().enumerate() {
                    if !keep.contains(&g) {
                        continue;
                    }
                    let seq = sub + u16_be(gsub, sub + 6 + i * 2) as usize;
                    if seq + 2 > gsub.len() {
                        continue;
                    }
                    let count = u16_be(gsub, seq) as usize;
                    if seq + 2 + count * 2 <= gsub.len() {
                        for k in 0..count {
                            add(u16_be(gsub, seq + 2 + k * 2), keep, &mut changed);
                        }
                    }
                }
            }
        }
        4 if fmt == 1 => {
            if sub + 6 > gsub.len() {
                return false;
            }
            let cov = sub + u16_be(gsub, sub + 2) as usize;
            let glyphs = read_coverage(gsub, cov);
            let n = (u16_be(gsub, sub + 4) as usize).min(glyphs.len());
            if sub + 6 + n * 2 <= gsub.len() {
                for (i, &first) in glyphs[..n].iter().enumerate() {
                    if !keep.contains(&first) {
                        continue;
                    }
                    let set_off = sub + u16_be(gsub, sub + 6 + i * 2) as usize;
                    if set_off + 2 > gsub.len() {
                        continue;
                    }
                    let lig_count = u16_be(gsub, set_off) as usize;
                    if set_off + 2 + lig_count * 2 > gsub.len() {
                        continue;
                    }
                    for j in 0..lig_count {
                        let lig = set_off + u16_be(gsub, set_off + 2 + j * 2) as usize;
                        if lig + 4 > gsub.len() {
                            continue;
                        }
                        let lig_glyph = u16_be(gsub, lig);
                        let comp_count = u16_be(gsub, lig + 2) as usize;
                        if comp_count == 0 || lig + 4 + (comp_count - 1) * 2 > gsub.len() {
                            continue;
                        }
                        let all_present = (0..comp_count - 1)
                            .all(|c| keep.contains(&u16_be(gsub, lig + 4 + c * 2)));
                        if all_present {
                            add(lig_glyph, keep, &mut changed);
                        }
                    }
                }
            }
        }
        7 if fmt == 1 && sub + 8 <= gsub.len() => {
            let ext_type = u16_be(gsub, sub + 2);
            let ext_off = sub + u32_be(gsub, sub + 4) as usize;
            if ext_type != 7 {
                return apply_gsub_subtable(gsub, ext_type, ext_off, keep, num_glyphs);
            }
        }
        _ => {}
    }
    changed
}

fn gsub_closure(gsub: &[u8], keep: &mut BTreeSet<u16>, num_glyphs: usize) {
    if gsub.len() < 10 {
        return;
    }
    let lookup_list = u16_be(gsub, 8) as usize;
    if lookup_list + 2 > gsub.len() {
        return;
    }
    let lookup_count = u16_be(gsub, lookup_list) as usize;
    if lookup_list + 2 + lookup_count * 2 > gsub.len() {
        return;
    }
    let mut lookups = Vec::with_capacity(lookup_count);
    for i in 0..lookup_count {
        lookups.push(lookup_list + u16_be(gsub, lookup_list + 2 + i * 2) as usize);
    }
    for _pass in 0..8 {
        let mut changed = false;
        for &l_off in &lookups {
            if l_off + 6 > gsub.len() {
                continue;
            }
            let ltype = u16_be(gsub, l_off);
            let sub_count = u16_be(gsub, l_off + 4) as usize;
            if l_off + 6 + sub_count * 2 > gsub.len() {
                continue;
            }
            for s in 0..sub_count {
                let sub = l_off + u16_be(gsub, l_off + 6 + s * 2) as usize;
                if apply_gsub_subtable(gsub, ltype, sub, keep, num_glyphs) {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

fn composite_closure(glyf: &[u8], offsets: &[usize], keep: &mut BTreeSet<u16>, num_glyphs: usize) {
    let mut queue: Vec<u16> = keep.iter().copied().collect();
    while let Some(gid) = queue.pop() {
        let g = gid as usize;
        if g + 1 >= offsets.len() {
            continue;
        }
        let start = offsets[g];
        let end = offsets[g + 1].min(glyf.len());
        if end <= start || start + 10 > end {
            continue;
        }
        if i16_be(glyf, start) >= 0 {
            continue;
        }
        let mut p = start + 10;
        while p + 4 <= end {
            let flags = u16_be(glyf, p);
            let comp = u16_be(glyf, p + 2);
            p += 4;
            if (comp as usize) < num_glyphs && keep.insert(comp) {
                queue.push(comp);
            }
            if flags & 0x0001 != 0 {
                p += 4;
            } else {
                p += 2;
            }
            if flags & 0x0008 != 0 {
                p += 2;
            } else if flags & 0x0040 != 0 {
                p += 4;
            } else if flags & 0x0080 != 0 {
                p += 8;
            }
            if flags & 0x0020 == 0 {
                break;
            }
        }
    }
}

fn subset_gvar(gvar: &[u8], keep: &BTreeSet<u16>) -> Option<Vec<u8>> {
    if gvar.len() < 20 {
        return None;
    }
    let glyph_count = u16_be(gvar, 12) as usize;
    let flags = u16_be(gvar, 14);
    let shared_off = u32_be(gvar, 8) as usize;
    let data_arr_off = u32_be(gvar, 16) as usize;
    let long = (flags & 1) != 0;
    let old_off_bytes = (glyph_count + 1) * if long { 4 } else { 2 };
    if 20 + old_off_bytes > gvar.len() || data_arr_off > gvar.len() || shared_off > gvar.len() {
        return None;
    }
    let mut old_offs = Vec::with_capacity(glyph_count + 1);
    for i in 0..=glyph_count {
        let o = if long {
            u32_be(gvar, 20 + i * 4) as usize
        } else {
            (u16_be(gvar, 20 + i * 2) as usize) * 2
        };
        old_offs.push(o);
    }

    let new_off_bytes = (glyph_count + 1) * 4;
    let prefix_end = 20 + new_off_bytes;
    // Copy any gap / sharedTuples stored after the old offset table cleanly.
    let shared_slice = if shared_off >= 20 + old_off_bytes && shared_off <= data_arr_off {
        &gvar[shared_off..data_arr_off]
    } else if shared_off >= data_arr_off && shared_off <= gvar.len() {
        // Rare ordering: sharedTuples after data; keep everything conservatively if invalid layout.
        return None;
    } else {
        &[]
    };
    let new_shared_off = prefix_end;
    let new_data_off = new_shared_off + shared_slice.len();
    let pad_data = (4 - (new_data_off % 4)) % 4;
    let new_data_arr_off = new_data_off + pad_data;

    let mut out = vec![0u8; new_data_arr_off];
    out[..20].copy_from_slice(&gvar[..20]);
    write_u32_be(&mut out, 8, new_shared_off as u32);
    write_u16_be(&mut out, 14, flags | 1);
    write_u32_be(&mut out, 16, new_data_arr_off as u32);
    if !shared_slice.is_empty() {
        out[new_shared_off..new_shared_off + shared_slice.len()].copy_from_slice(shared_slice);
    }

    let mut cursor = 0usize;
    for g in 0..glyph_count {
        write_u32_be(&mut out, 20 + g * 4, cursor as u32);
        if !keep.contains(&(g as u16)) {
            continue;
        }
        let s = data_arr_off.saturating_add(old_offs[g]);
        let e = data_arr_off.saturating_add(old_offs[g + 1]);
        if e > s && e <= gvar.len() {
            let chunk = &gvar[s..e];
            out.extend_from_slice(chunk);
            cursor += chunk.len();
            if chunk.len() % 2 != 0 {
                out.push(0);
                cursor += 1;
            }
        }
    }
    write_u32_be(&mut out, 20 + glyph_count * 4, cursor as u32);
    Some(out)
}

/// Subsets a TrueType font to the glyphs needed for `chars` (preserving
/// `cmap`, metrics, hints, variable axes/deltas, and GSUB ligatures/alternates).
/// Returns raw bytes unchanged if the input is CFF or malformed.
pub fn subset_ttf(raw: &[u8], chars: &BTreeSet<char>) -> Vec<u8> {
    if raw.len() < 12 || chars.is_empty() {
        return raw.to_vec();
    }
    let dir = table_directory(raw, 0);
    if !dir.contains_key(b"head")
        || !dir.contains_key(b"maxp")
        || !dir.contains_key(b"cmap")
        || !dir.contains_key(b"loca")
        || !dir.contains_key(b"glyf")
    {
        return raw.to_vec();
    }
    let flavor = u32_be(raw, 0);
    let mut tables = BTreeMap::new();
    for (&tag, rec) in &dir {
        if DROP_TABLES.contains(&tag) {
            continue;
        }
        if rec.offset.saturating_add(rec.length) <= raw.len() {
            tables.insert(tag, raw[rec.offset..rec.offset + rec.length].to_vec());
        }
    }

    let (head, maxp, cmap_bytes, loca, glyf) = match (
        tables.get(b"head"),
        tables.get(b"maxp"),
        tables.get(b"cmap"),
        tables.get(b"loca"),
        tables.get(b"glyf"),
    ) {
        (Some(h), Some(m), Some(c), Some(l), Some(g)) if h.len() >= 54 && m.len() >= 6 => {
            (h.clone(), m, c, l.clone(), g.clone())
        }
        _ => return raw.to_vec(),
    };
    let num_glyphs = u16_be(maxp, 4) as usize;
    if num_glyphs == 0 {
        return raw.to_vec();
    }
    let short_loca = u16_be(&head, 50) == 0;
    let Some(offsets) = read_loca(&loca, num_glyphs, short_loca) else {
        return raw.to_vec();
    };

    let cmap = read_cmap(cmap_bytes);
    let mut keep = BTreeSet::new();
    keep.insert(0u16);
    for &ch in chars {
        let gid = cmap.glyph(u32::from(ch));
        if (gid as usize) < num_glyphs {
            keep.insert(gid);
        }
    }
    if let Some(gsub) = tables.get(b"GSUB") {
        gsub_closure(gsub, &mut keep, num_glyphs);
    }
    composite_closure(&glyf, &offsets, &mut keep, num_glyphs);

    let mut new_glyf = Vec::new();
    let mut new_loca = vec![0u8; (num_glyphs + 1) * 4];
    for g in 0..num_glyphs {
        write_u32_be(&mut new_loca, g * 4, new_glyf.len() as u32);
        if !keep.contains(&(g as u16)) {
            continue;
        }
        let s = offsets[g];
        let e = offsets[g + 1].min(glyf.len());
        if e > s {
            new_glyf.extend_from_slice(&glyf[s..e]);
            let pad = (4 - (new_glyf.len() % 4)) % 4;
            new_glyf.resize(new_glyf.len() + pad, 0);
        }
    }
    write_u32_be(&mut new_loca, num_glyphs * 4, new_glyf.len() as u32);

    let mut new_head = head;
    write_u16_be(&mut new_head, 50, 1); // Long `loca` offsets.
    tables.insert(*b"head", new_head);
    tables.insert(*b"loca", new_loca);
    tables.insert(*b"glyf", new_glyf);

    if let Some(gvar) = tables.get(b"gvar")
        && let Some(sub_gvar) = subset_gvar(gvar, &keep)
    {
        tables.insert(*b"gvar", sub_gvar);
    }

    build_font(&tables, flavor)
}

/// Reads a downloaded TTF from disk and subsets it to `chars`. Returns `None`
/// if the file cannot be read or is empty.
pub fn read_and_subset_font(path: &Path, chars: &BTreeSet<char>) -> Option<Vec<u8>> {
    let raw = std::fs::read(path).ok()?;
    if raw.is_empty() {
        return None;
    }
    Some(subset_ttf(&raw, chars))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font_sfnt::table_checksum;

    fn make_subset_test_ttf() -> Vec<u8> {
        // 4 glyphs: 0 (.notdef), 1 ('A' simple), 2 ('B' simple), 3 ('C' composite referencing 2).
        let mut head = vec![0u8; 54];
        write_u32_be(&mut head, 0, 0x0001_0000);
        write_u16_be(&mut head, 18, 1000);
        write_u16_be(&mut head, 50, 1);

        let mut maxp = vec![0u8; 6];
        write_u32_be(&mut maxp, 0, 0x0001_0000);
        write_u16_be(&mut maxp, 4, 4);

        // Minimal cmap format 4 mapping U+0041..'C' (65..=67) -> gids 1..=3 (2 segments).
        let mut cmap = vec![0u8; 4 + 8 + 14 + 16];
        write_u16_be(&mut cmap, 2, 1);
        write_u16_be(&mut cmap, 4, 3);
        write_u16_be(&mut cmap, 6, 1);
        write_u32_be(&mut cmap, 8, 12);
        write_u16_be(&mut cmap, 12, 4); // fmt 4
        write_u16_be(&mut cmap, 14, 30);
        write_u16_be(&mut cmap, 18, 4); // segCountX2 = 2 segs
        write_u16_be(&mut cmap, 26, 67); // end[0]
        write_u16_be(&mut cmap, 28, 0xffff);
        write_u16_be(&mut cmap, 32, 65); // start[0]
        write_u16_be(&mut cmap, 34, 0xffff);
        write_u16_be(&mut cmap, 36, (-64i16) as u16); // delta[0]: 65 - 64 = 1
        write_u16_be(&mut cmap, 38, 1); // delta[1]
        // idRangeOffset[0..=1] = 0 at offsets 40, 42 -> need 44 bytes total
        cmap.resize(44, 0);
        write_u16_be(&mut cmap, 14, 32);

        let mut glyf = Vec::new();
        let mut loca = vec![0u8; 5 * 4];
        // glyph 0: simple 16 bytes
        write_u32_be(&mut loca, 0, glyf.len() as u32);
        glyf.resize(glyf.len() + 16, 1);
        // glyph 1: simple 20 bytes
        write_u32_be(&mut loca, 4, glyf.len() as u32);
        glyf.resize(glyf.len() + 20, 2);
        // glyph 2: simple 24 bytes
        write_u32_be(&mut loca, 8, glyf.len() as u32);
        glyf.resize(glyf.len() + 24, 3);
        // glyph 3: composite referencing glyph 2
        write_u32_be(&mut loca, 12, glyf.len() as u32);
        let comp_at = glyf.len();
        glyf.resize(comp_at + 16, 0xff);
        write_u16_be(&mut glyf, comp_at, 0xffff); // numberOfContours = -1
        write_u16_be(&mut glyf, comp_at + 10, 0x0000); // flags = byte args, no scale, last
        write_u16_be(&mut glyf, comp_at + 12, 2); // component glyph 2
        write_u32_be(&mut loca, 16, glyf.len() as u32);

        // Minimal gvar with 4 glyphs and long offsets.
        let mut gvar = vec![0u8; 20 + 5 * 4 + 16];
        write_u16_be(&mut gvar, 0, 1);
        write_u16_be(&mut gvar, 4, 1);
        write_u32_be(&mut gvar, 8, 20 + 5 * 4);
        write_u16_be(&mut gvar, 12, 4);
        write_u16_be(&mut gvar, 14, 1);
        write_u32_be(&mut gvar, 16, 20 + 5 * 4);
        for (i, off) in [0u32, 4, 8, 12, 16].into_iter().enumerate() {
            write_u32_be(&mut gvar, 20 + i * 4, off);
        }

        let mut tables = BTreeMap::new();
        tables.insert(*b"head", head);
        tables.insert(*b"maxp", maxp);
        tables.insert(*b"cmap", cmap);
        tables.insert(*b"loca", loca);
        tables.insert(*b"glyf", glyf);
        tables.insert(*b"gvar", gvar);
        tables.insert(*b"DSIG", vec![0u8; 32]);
        build_font(&tables, 0x0001_0000)
    }

    #[test]
    fn subset_drops_unreferenced_glyphs_keeps_composites_and_updates_checksums() {
        let full = make_subset_test_ttf();
        let sub_a = subset_ttf(&full, &BTreeSet::from(['A']));
        assert!(sub_a.len() < full.len());
        assert_eq!(table_checksum(&sub_a), 0xb1b0_afba);
        let dir = table_directory(&sub_a, 0);
        assert!(!dir.contains_key(b"DSIG"));
        let loca = &sub_a[dir[b"loca"].offset..dir[b"loca"].offset + dir[b"loca"].length];
        let offs = read_loca(loca, 4, false).unwrap();
        assert!(offs[1] > offs[0]); // .notdef kept
        assert!(offs[2] > offs[1]); // 'A' kept
        assert_eq!(offs[3], offs[2]); // 'B' dropped
        assert_eq!(offs[4], offs[3]); // 'C' dropped

        // Selecting composite 'C' also pulls component 'B' (gid 2).
        let sub_c = subset_ttf(&full, &BTreeSet::from(['C']));
        let dir_c = table_directory(&sub_c, 0);
        let loca_c = &sub_c[dir_c[b"loca"].offset..dir_c[b"loca"].offset + dir_c[b"loca"].length];
        let offs_c = read_loca(loca_c, 4, false).unwrap();
        assert!(offs_c[1] > offs_c[0]); // .notdef kept
        assert_eq!(offs_c[2], offs_c[1]); // 'A' dropped
        assert!(offs_c[3] > offs_c[2]); // 'B' pulled by composite 'C'
        assert!(offs_c[4] > offs_c[3]); // 'C' kept
    }
}
