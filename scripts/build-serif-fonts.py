#!/usr/bin/env python3
"""Builds the bundled serif pairing under assets/fonts/ (DESIGN.md §15.2).

Inputs are the fontsource packages the Electron app ships (no downloads):
  --source-serif  .../@fontsource-variable/source-serif-4   (files/*-standard-*.woff2, LICENSE)
  --noto-serif-sc .../@fontsource-variable/noto-serif-sc    (files/*-wght-normal.woff2, LICENSE)

Output (variable TrueType fonts/collections, weight axis only, stored zlib-compressed):
  MarkloreSerifLatin-Roman.ttf.z, MarkloreSerifLatin-Italic.ttf.z   family "Marklore Serif Latin"
  MarkloreSerifSC.ttc.z                                             families "Marklore Serif SC" & "Marklore Serif SC Strong"
  OFL-SourceSerif4.txt, OFL-NotoSerifSC.txt

What is done to the fonts, and why:
- The fontsource files are unicode-range slices of the variable fonts. Each
  slice is decoded, and for Source Serif its optical-size axis is fixed
  (--opsz, default 17 = 16 px x 104 %: the gate cannot drive axes per size).
- The slices are merged with fontTools.merge, which refuses variable fonts:
  each slice is instanced to its default weight for the merge (outlines at
  the default are the slice's own default outlines), and the weight
  variations (gvar) are put back per glyph afterwards. Glyph names in the
  slices are not real names (post format 3), so the merge's own renaming
  of repeated names is kept and mapped back glyph by glyph. Kerning and mark
  positions keep their default-weight values (their variation store cannot
  be merged); outlines and advances vary as in the original.
- Named instances every 25 units (300 ... 800) make each weight step (incl.
  heading steps 425 ... 675) a real face: DirectWrite matches a variable
  font by its named instances, so the gate needs no axis code.
- Latin: unitsPerEm 1000 -> 962, so every outline and metric is 104 % of the
  original at a given font size (Electron's `size-adjust: 104%`).
- Chinese: a TrueType collection sharing glyph/variation tables between two
  families: "Marklore Serif SC" shifted down by CJK_BOOST (100, body text)
  and "Marklore Serif SC Strong" shifted down by CJK_STRONG_BOOST (175,
  strong text and headings), each capped at 900.
- Renamed (Source Serif has the Reserved Font Name "Source"), with a
  description of the changes in name ID 10.
"""

import argparse
import glob
import io
import os
import re
import sys
import zlib

from fontTools import merge as ft_merge
from fontTools import subset as ft_subset
from fontTools.otlLib.builder import buildStatTable
from fontTools.ttLib import TTCollection, TTFont, newTable
from fontTools.ttLib.tables._f_v_a_r import Axis, NamedInstance
from fontTools.varLib import instancer

LATIN_UPEM = 962  # round(1000 / 1.04): Electron's size-adjust 104 %
CJK_BOOST = 100
CJK_STRONG_BOOST = 175
INSTANCES = list(range(300, 801, 25))
NAMES = {300: "Light", 400: "Regular", 500: "Medium", 600: "SemiBold", 700: "Bold", 800: "ExtraBold"}
SLICE_ORDER = ["latin", "latin-ext", "vietnamese", "greek", "cyrillic", "cyrillic-ext"]


def log(msg):
    print(msg, flush=True)


def to_bytes(font):
    buf = io.BytesIO()
    font.flavor = None
    font.save(buf)
    return buf.getvalue()


def prepare(path, pin):
    """(variable font with only the weight axis, static default bytes for the merge)."""
    font = TTFont(path)
    font.flavor = None
    if pin:
        font = instancer.instantiateVariableFont(font, pin)
    data = to_bytes(font)
    var = TTFont(io.BytesIO(data))
    static = TTFont(io.BytesIO(data))
    default = next(a.defaultValue for a in static["fvar"].axes if a.axisTag == "wght")
    static = instancer.instantiateVariableFont(static, {"wght": default})
    for tag in ("BASE", "STAT", "HVAR", "VVAR", "MVAR", "cvar", "gvar", "fvar", "avar"):
        if tag in static:
            del static[tag]
    if "GDEF" in static:
        gdef = static["GDEF"].table
        if getattr(gdef, "VarStore", None) is not None:
            gdef.VarStore = None
        gdef.Version = 0x00010002 if getattr(gdef, "MarkGlyphSetsDef", None) else 0x00010000
    return var, to_bytes(static)


class BytesMerger(ft_merge.Merger):
    def _openFonts(self, fontfiles):
        fonts = [TTFont(io.BytesIO(b)) for b in fontfiles]
        for i, font in enumerate(fonts):
            font._merger__fontfile = "slice%d" % i
            font._merger__name = font["name"].getDebugName(4)
        return fonts


def merge_variable(paths, pin):
    var_fonts, statics = [], []
    for p in paths:
        v, s = prepare(p, pin)
        var_fonts.append(v)
        statics.append(s)
    captured = []
    original = ft_merge.computeMegaGlyphOrder

    def capture(merger, orders):
        original(merger, orders)
        captured.append([list(o) for o in orders])

    ft_merge.computeMegaGlyphOrder = capture
    try:
        merger = BytesMerger(options=ft_merge.Options(drop_tables=["BASE", "STAT", "DSIG", "vhea", "vmtx"]))
        mega = merger.merge(statics)
    finally:
        ft_merge.computeMegaGlyphOrder = original
    renamed = captured[0]
    variations = {}
    for vf, order in zip(var_fonts, renamed):
        src_order = vf.getGlyphOrder()
        src = vf["gvar"].variations
        assert len(src_order) == len(order)
        for gid, name in enumerate(order):
            variations.setdefault(name, src.get(src_order[gid], []))
    gvar = newTable("gvar")
    gvar.version = 1
    gvar.reserved = 0
    gvar.variations = {g: variations.get(g, []) for g in mega.getGlyphOrder()}
    mega["gvar"] = gvar
    first = var_fonts[0]
    axis = next(a for a in first["fvar"].axes if a.axisTag == "wght")
    segments = first["avar"].segments.get("wght", {-1.0: -1.0, 0.0: 0.0, 1.0: 1.0})
    cmaps = [set(vf.getBestCmap()) for vf in var_fonts]
    return mega, (axis.minValue, axis.defaultValue, axis.maxValue), segments, set().union(*cmaps)


def instance_name(w, italic):
    base = NAMES.get(w, "Weight %d" % w)
    if italic:
        return "Italic" if base == "Regular" else base + " Italic"
    return base


def finish(font, family, ps_family, italic, axis_range, segments, shift, copyright, description, version):
    name = newTable("name")
    name.names = []
    lo, default, hi = (v - shift for v in axis_range)
    style = "Italic" if italic else "Regular"
    ps_style = "Italic" if italic else "Regular"

    def add(name_id, text):
        name.setName(text, name_id, 3, 1, 0x409)

    add(0, copyright)
    add(1, family)
    add(2, style)
    add(3, "%s;MARKLORE;%s-%s" % (version, ps_family, ps_style))
    add(4, family if not italic else family + " Italic")
    add(5, "Version %s" % version)
    add(6, "%s-%s" % (ps_family, ps_style))
    add(10, description)
    add(13, "This Font Software is licensed under the SIL Open Font License, Version 1.1.")
    add(14, "https://openfontlicense.org")
    add(25, ps_family + ("Italic" if italic else ""))
    font["name"] = name

    fvar = newTable("fvar")
    a = Axis()
    a.axisTag = "wght"
    a.minValue, a.defaultValue, a.maxValue = float(lo), float(default), float(hi)
    a.axisNameID = name.addName("Weight")
    a.flags = 0
    fvar.axes = [a]
    fvar.instances = []
    for w in INSTANCES:
        if not lo <= w <= hi:
            continue
        inst = NamedInstance()
        inst.coordinates = {"wght": float(w)}
        inst.subfamilyNameID = name.addName(instance_name(w, italic))
        inst.postscriptNameID = name.addName("%s-%s" % (ps_family, instance_name(w, italic).replace(" ", "")))
        inst.flags = 0
        fvar.instances.append(inst)
    font["fvar"] = fvar
    avar = newTable("avar")
    avar.segments = {"wght": dict(segments)}
    font["avar"] = avar

    values = [
        {"value": w, "name": NAMES.get(w, "Weight %d" % w), **({"flags": 0x2} if w == 400 else {})}
        for w in INSTANCES
        if lo <= w <= hi
    ]
    axes = [
        {"tag": "wght", "name": "Weight", "values": values},
        {
            "tag": "ital",
            "name": "Italic",
            "values": [{"value": 1, "name": "Italic"}] if italic else [{"value": 0, "name": "Roman", "flags": 0x2, "linkedValue": 1}],
        },
    ]
    buildStatTable(font, axes, elidedFallbackName="Regular")

    os2 = font["OS/2"]
    os2.usWeightClass = int(max(1, min(1000, default)))
    sel = os2.fsSelection & ~(0x01 | 0x20 | 0x40)
    sel |= 0x01 if italic else 0x40
    os2.fsSelection = sel
    font["head"].macStyle = 0x02 if italic else 0
    font["post"].formatType = 3.0
    font["post"].italicAngle = font["post"].italicAngle


def prune(font, unicodes):
    """Drops glyphs nothing reaches (repeated copies the merge renamed)."""
    opts = ft_subset.Options()
    opts.layout_features = ["*"]
    opts.layout_scripts = ["*"]
    opts.name_IDs = ["*"]
    opts.name_languages = ["*"]
    opts.name_legacy = True
    opts.notdef_glyph = True
    opts.notdef_outline = True
    opts.glyph_names = False
    opts.hinting = True
    opts.legacy_kern = True
    opts.drop_tables = []
    opts.passthrough_tables = True
    opts.prune_unicode_ranges = False
    sub = ft_subset.Subsetter(opts)
    sub.populate(unicodes=sorted(unicodes))
    sub.subset(font)


def check(data, family, weights, upem, cmap_size, check_advance=False, sample_cjk_path=None, font_number=None, cjk_pairs=None):
    open_kw = {"fontNumber": font_number} if font_number is not None else {}
    f = TTFont(io.BytesIO(data), **open_kw)
    assert f["head"].unitsPerEm == upem, f["head"].unitsPerEm
    got = [i.coordinates["wght"] for i in f["fvar"].instances]
    assert got == [float(w) for w in weights], got
    assert f["name"].getDebugName(1) == family
    assert len(f.getBestCmap()) == cmap_size, (len(f.getBestCmap()), cmap_size)
    # The variations fit the outlines: instancing must vary outlines (and advances when expected).
    s400 = instancer.instantiateVariableFont(TTFont(io.BytesIO(data), **open_kw), {"wght": 400})
    smax = instancer.instantiateVariableFont(TTFont(io.BytesIO(data), **open_kw), {"wght": weights[-1]})
    assert "gvar" not in s400 and "gvar" not in smax
    g400 = s400["glyf"]
    gmax = smax["glyf"]
    outline_diffs = sum(1 for g in s400.getGlyphOrder() if g400[g].getCoordinates(g400)[0] != gmax[g].getCoordinates(gmax)[0])
    assert outline_diffs > 0, "instancing 400 vs max weight produced identical outlines"
    if check_advance:
        adv_diffs = sum(1 for g in s400.getGlyphOrder() if s400["hmtx"][g][0] != smax["hmtx"][g][0])
        assert adv_diffs > 0, "instancing 400 vs max weight produced identical advances"
    if sample_cjk_path is not None:
        orig = TTFont(sample_cjk_path)
        orig.flavor = None
        orig_raw = to_bytes(orig)
        pairs = cjk_pairs or ((400, 400 + CJK_BOOST), (weights[-1], weights[-1] + CJK_BOOST))
        for built_w, orig_w in pairs:
            built_inst = instancer.instantiateVariableFont(TTFont(io.BytesIO(data), **open_kw), {"wght": built_w})
            orig_inst = instancer.instantiateVariableFont(TTFont(io.BytesIO(orig_raw)), {"wght": orig_w})
            cmap_built = built_inst.getBestCmap()
            cmap_orig = orig_inst.getBestCmap()
            shared_cp = next(cp for cp in cmap_orig if cp in cmap_built)
            g_built = built_inst["glyf"][cmap_built[shared_cp]].getCoordinates(built_inst["glyf"])[0]
            g_orig = orig_inst["glyf"][cmap_orig[shared_cp]].getCoordinates(orig_inst["glyf"])[0]
            assert g_built == g_orig, "CJK weight %d did not match original weight %d" % (built_w, orig_w)
    return len(f.getGlyphOrder())


def license_text(src_dir, copyright):
    body = open(os.path.join(src_dir, "LICENSE"), encoding="utf-8").read().splitlines()
    # fontsource's LICENSE starts with a generic copyright line; use the font's own.
    return copyright + "\n" + "\n".join(body[1:]).rstrip() + "\n"


def write(out, filename, data):
    path = os.path.join(out, filename)
    with open(path, "wb") as fh:
        fh.write(data)
    return path


def build_latin(src, out, opsz):
    results = []
    for italic in (False, True):
        kind = "italic" if italic else "normal"
        paths = sorted(
            glob.glob(os.path.join(src, "files", "source-serif-4-*-standard-%s.woff2" % kind)),
            key=lambda p: SLICE_ORDER.index(re.search(r"source-serif-4-(.+)-standard", p).group(1)),
        )
        assert len(paths) == 6, paths
        copyright = TTFont(paths[0])["name"].getDebugName(0)
        mega, axis_range, segments, unicodes = merge_variable(paths, {"opsz": opsz})
        mega["head"].unitsPerEm = LATIN_UPEM
        desc = (
            "Marklore's build of Source Serif 4 (fontsource slices merged): optical size fixed at %g, "
            "outlines and metrics 104 %% of the original (unitsPerEm %d), named instances every 25 "
            "weight units, kerning at the default weight, renamed. SIL Open Font License 1.1." % (opsz, LATIN_UPEM)
        )
        finish(mega, "Marklore Serif Latin", "MarkloreSerifLatin", italic, axis_range, segments, 0, copyright, desc, "4.004")
        prune(mega, unicodes)
        data = to_bytes(mega)
        glyphs = check(data, "Marklore Serif Latin", INSTANCES, LATIN_UPEM, len(unicodes), check_advance=True)
        name = "MarkloreSerifLatin-%s.ttf" % ("Italic" if italic else "Roman")
        results.append((name, data, glyphs, len(unicodes)))
    return results, copyright


def cjk_slice_key(path):
    tag = re.search(r"noto-serif-sc-(.+)-wght", os.path.basename(path)).group(1)
    return (0, int(tag), "") if tag.isdigit() else (1, 0, tag)


def build_cjk(src, out):
    paths = sorted(
        glob.glob(os.path.join(src, "files", "noto-serif-sc-*-wght-normal.woff2")),
        key=cjk_slice_key,
    )
    assert len(paths) >= 100, len(paths)
    copyright = TTFont(paths[0])["name"].getDebugName(0)
    mega, axis_range, segments, unicodes = merge_variable(paths, None)
    desc = (
        "Marklore's build of Noto Serif SC (fontsource slices merged): weight axis shifted down by %d, "
        "so weight w draws the original weight w + %d (capped at 900); named instances every 25 weight "
        "units, positioning at the default weight, renamed. SIL Open Font License 1.1." % (CJK_BOOST, CJK_BOOST)
    )
    finish(mega, "Marklore Serif SC", "MarkloreSerifSC", False, axis_range, segments, CJK_BOOST, copyright, desc, "2.003")
    prune(mega, unicodes)
    body_data = to_bytes(mega)

    strong = TTFont(io.BytesIO(body_data))
    desc_strong = (
        "Marklore's build of Noto Serif SC Strong (fontsource slices merged): weight axis shifted down by %d, "
        "so weight w draws the original weight w + %d (capped at 900); named instances every 25 weight "
        "units, positioning at the default weight, renamed. SIL Open Font License 1.1." % (CJK_STRONG_BOOST, CJK_STRONG_BOOST)
    )
    finish(strong, "Marklore Serif SC Strong", "MarkloreSerifSCStrong", False, axis_range, segments, CJK_STRONG_BOOST, copyright, desc_strong, "2.003")
    strong_data = to_bytes(strong)

    ttc = TTCollection()
    ttc.fonts = [TTFont(io.BytesIO(body_data)), TTFont(io.BytesIO(strong_data))]
    ttc_buf = io.BytesIO()
    ttc.save(ttc_buf, shareTables=True)
    ttc_data = ttc_buf.getvalue()

    lo_body, hi_body = axis_range[0] - CJK_BOOST, axis_range[2] - CJK_BOOST
    weights_body = [w for w in INSTANCES if lo_body <= w <= hi_body]
    glyphs = check(
        ttc_data,
        "Marklore Serif SC",
        weights_body,
        mega["head"].unitsPerEm,
        len(unicodes),
        check_advance=True,
        sample_cjk_path=paths[0],
        font_number=0,
        cjk_pairs=((400, 400 + CJK_BOOST), (800, 800 + CJK_BOOST)),
    )

    lo_strong, hi_strong = axis_range[0] - CJK_STRONG_BOOST, axis_range[2] - CJK_STRONG_BOOST
    weights_strong = [w for w in INSTANCES if lo_strong <= w <= hi_strong]
    check(
        ttc_data,
        "Marklore Serif SC Strong",
        weights_strong,
        mega["head"].unitsPerEm,
        len(unicodes),
        check_advance=True,
        sample_cjk_path=paths[0],
        font_number=1,
        cjk_pairs=((450, 450 + CJK_STRONG_BOOST), (525, 525 + CJK_STRONG_BOOST), (700, 700 + CJK_STRONG_BOOST)),
    )
    return [("MarkloreSerifSC.ttc", ttc_data, glyphs, len(unicodes))], copyright


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--source-serif", required=True)
    ap.add_argument("--noto-serif-sc", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--opsz", type=float, default=17.0)
    ap.add_argument("--keep-ttf", action="store_true", help="also write the uncompressed .ttf files")
    args = ap.parse_args()
    os.makedirs(args.out, exist_ok=True)
    latin, latin_copy = build_latin(args.source_serif, args.out, args.opsz)
    cjk, cjk_copy = build_cjk(args.noto_serif_sc, args.out)
    for name, data, glyphs, chars in latin + cjk:
        packed = zlib.compress(data, 9)
        write(args.out, name + ".z", packed)
        if args.keep_ttf:
            write(args.out, name, data)
        log("%-32s glyphs=%5d chars=%5d ttf=%9d bytes  zlib=%9d bytes" % (name, glyphs, chars, len(data), len(packed)))
    with open(os.path.join(args.out, "OFL-SourceSerif4.txt"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(license_text(args.source_serif, latin_copy))
    with open(os.path.join(args.out, "OFL-NotoSerifSC.txt"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(license_text(args.noto_serif_sc, cjk_copy))


if __name__ == "__main__":
    sys.exit(main())
