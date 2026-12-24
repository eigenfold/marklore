#!/usr/bin/env python3
"""Generate deterministic THIRD-PARTY-NOTICES.txt from cargo tree + metadata."""

from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from collections import Counter, defaultdict

OWN_CRATES = frozenset({
    "marklore-ai",
    "marklore-core",
    "marklore-gate",
    "marklore-index",
    "marklore-math",
})

ALLOWED_LICENSES = frozenset({
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "CC0-1.0",
    "OFL-1.1",
    "MPL-2.0",
})

MIT_BODY = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""

BSD3_BODY = """\
Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.
  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.
  * Neither the name of the copyright holder nor the names of its
    contributors may be used to endorse or promote products derived
    from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE."""

ZLIB_BODY = """\
This software is provided 'as-is', without any express or implied
warranty. In no event will the authors be held liable for any damages
arising from the use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not
   claim that you wrote the original software. If you use this software
   in a product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution."""

# Crates whose published crates.io tarballs omit LICENSE files even though
# their Cargo.toml declares a valid SPDX license and source headers / README
# document the attribution. Audited against the local cargo registry cache.
# Each entry pins (expected_spdx, notice_header, tuple_of_license_kinds).
MISSING_FILE_FALLBACKS: dict[str, tuple[str, str, tuple[str, ...]]] = {
    "accesskit": (
        "MIT OR Apache-2.0",
        "Copyright 2021-2024 The AccessKit Authors\n"
        "Copyright 2018 The kurbo Authors\n"
        "Derived in part from Chromium's accessibility abstraction:\n"
        "Copyright 2018-2021 The Chromium Authors. All rights reserved.",
        ("MIT", "Apache-2.0", "BSD-3-Clause"),
    ),
    "accesskit_consumer": (
        "MIT OR Apache-2.0",
        "Copyright 2021-2024 The AccessKit Authors\n"
        "Derived in part from Chromium's accessibility abstraction:\n"
        "Copyright 2018-2021 The Chromium Authors. All rights reserved.",
        ("MIT", "Apache-2.0", "BSD-3-Clause"),
    ),
    "accesskit_windows": (
        "MIT OR Apache-2.0",
        "Copyright 2021-2024 The AccessKit Authors\n"
        "Derived in part from Chromium's accessibility abstraction:\n"
        "Copyright 2018-2021 The Chromium Authors. All rights reserved.",
        ("MIT", "Apache-2.0", "BSD-3-Clause"),
    ),
    "lyon_geom": (
        "MIT OR Apache-2.0",
        "Copyright (c) Nicolas Silva <nical@fastmail.com> (https://github.com/nical/lyon)",
        ("MIT", "Apache-2.0"),
    ),
    "lyon_path": (
        "MIT OR Apache-2.0",
        "Copyright (c) Nicolas Silva <nical@fastmail.com> (https://github.com/nical/lyon)",
        ("MIT", "Apache-2.0"),
    ),
    "profiling": (
        "MIT OR Apache-2.0",
        "Copyright (c) Philip Degarmo <aclysma@gmail.com> (https://github.com/aclysma/profiling)",
        ("MIT", "Apache-2.0"),
    ),
    "ratex-font": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "ratex-katex-fonts": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "ratex-layout": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "ratex-lexer": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "ratex-parser": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "ratex-types": (
        "MIT",
        "Copyright (c) RaTeX contributors (https://github.com/erweixin/RaTeX)",
        ("MIT",),
    ),
    "seahash": (
        "MIT",
        "Copyright (c) ticki <ticki@users.noreply.github.com>, Tom Almeida <tom@tommoa.me> (https://gitlab.redox-os.org/redox-os/seahash)",
        ("MIT",),
    ),
    "svg_fmt": (
        "MIT/Apache-2.0",
        "Copyright (c) Nicolas Silva <nical@fastmail.com> (https://github.com/nical/rust_debug)",
        ("MIT", "Apache-2.0"),
    ),
    "taffy": (
        "MIT",
        "Copyright (c) Alice Cecile, Johnathan Kelley, Nico Burns, and Taffy contributors (https://github.com/DioxusLabs/taffy)",
        ("MIT",),
    ),
    "zune-inflate": (
        "MIT OR Apache-2.0 OR Zlib",
        "Copyright (c) 2023 zune-image developers (https://github.com/etemesi254/zune-image/tree/main/zune-inflate)",
        ("MIT", "Apache-2.0", "Zlib"),
    ),
}

FONT_ROLES = [
    ("OFL-SourceSerif4.txt", "Source Serif 4 (bundled desktop Marklore Serif Latin + standalone export WOFF2)"),
    ("OFL-JetBrainsMono.txt", "JetBrains Mono Variable (standalone export WOFF2)"),
    ("OFL-NotoSansSC.txt", "Noto Sans SC (on-demand reading font, fonts-v1)"),
    ("OFL-NotoSerifSC.txt", "Noto Serif SC (on-demand reading font, fonts-v1)"),
    ("OFL-LXGWWenKaiScreen.txt", "LXGW WenKai Screen (on-demand reading font, fonts-v1)"),
    ("OFL-Literata.txt", "Literata / Literata Italic (on-demand reading font, fonts-v1)"),
    ("OFL-MapleMonoCN.txt", "Maple Mono CN / Maple Mono CN Italic (on-demand code font, fonts-v1)"),
]

LICENSE_FILE_PREFIXES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")
TOKEN_RE = re.compile(r"\(|\)|/|AND|OR|[^\s()/]+")


def normalize_text(text: str) -> str:
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").split("\n")]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


def read_normalized(path: str) -> str:
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        return normalize_text(fh.read())


def parse_spdx_tokens(expr: str) -> list[str]:
    return TOKEN_RE.findall(expr.strip())


def check_spdx_expression(expr: str | None) -> tuple[bool, set[str], set[str]]:
    """Validate an SPDX expression against ALLOWED_LICENSES.

    Returns (is_allowed, disallowed_atoms, all_atoms).
    """
    if not expr or not expr.strip():
        return (False, {"<missing>"}, set())

    tokens = parse_spdx_tokens(expr)
    pos = 0
    all_atoms: set[str] = set()

    def parse_or() -> tuple[bool, set[str]]:
        nonlocal pos
        ok_left, bad_left = parse_and()
        branches = [(ok_left, bad_left)]
        while pos < len(tokens) and tokens[pos] in ("OR", "/"):
            pos += 1
            branches.append(parse_and())
        if any(ok for ok, _ in branches):
            return (True, set())
        merged_bad: set[str] = set()
        for _, bad in branches:
            merged_bad.update(bad)
        return (False, merged_bad)

    def parse_and() -> tuple[bool, set[str]]:
        nonlocal pos
        ok, bad = parse_atom()
        all_ok = ok
        all_bad = set(bad)
        while pos < len(tokens) and tokens[pos] == "AND":
            pos += 1
            ok_r, bad_r = parse_atom()
            all_ok = all_ok and ok_r
            all_bad.update(bad_r)
        return (all_ok, set() if all_ok else all_bad)

    def parse_atom() -> tuple[bool, set[str]]:
        nonlocal pos
        if pos >= len(tokens):
            raise ValueError(f"Unexpected end of license expression: {expr!r}")
        tok = tokens[pos]
        if tok == "(":
            pos += 1
            res = parse_or()
            if pos >= len(tokens) or tokens[pos] != ")":
                raise ValueError(f"Unclosed '(' in license expression: {expr!r}")
            pos += 1
            return res
        if tok in (")", "AND", "OR", "/"):
            raise ValueError(f"Unexpected token {tok!r} in license expression: {expr!r}")
        pos += 1
        # Strip optional WITH exception suffix? Treat WITH <exc> explicitly if encountered.
        if pos < len(tokens) and tokens[pos] == "WITH":
            if pos + 1 >= len(tokens):
                raise ValueError(f"Dangling WITH in license expression: {expr!r}")
            full = f"{tok} WITH {tokens[pos + 1]}"
            pos += 2
            all_atoms.add(full)
            return (False, {full})
        all_atoms.add(tok)
        if tok in ALLOWED_LICENSES:
            return (True, set())
        return (False, {tok})

    ok, bad = parse_or()
    if pos != len(tokens):
        raise ValueError(f"Trailing tokens {tokens[pos:]!r} in license expression: {expr!r}")
    return (ok, bad, all_atoms)


def load_canonical_apache(root: str) -> str:
    raw = read_normalized(os.path.join(root, "vendor", "gpui-fast", "LICENSE"))
    idx = raw.find("Apache License")
    if idx < 0:
        raise RuntimeError("Could not locate 'Apache License' header in vendor/gpui-fast/LICENSE")
    return normalize_text(raw[idx:])


def find_crate_license_texts(pkg: dict, apache_body: str) -> tuple[list[tuple[str, str]], bool]:
    """Return ([(file_label, normalized_text), ...], used_fallback)."""
    pdir = os.path.dirname(pkg["manifest_path"])
    found_files: list[str] = []
    lf = pkg.get("license_file")
    if lf:
        lf_path = os.path.join(pdir, lf)
        if not os.path.isfile(lf_path):
            raise RuntimeError(
                f"Declared license_file {lf!r} missing for {pkg['name']} {pkg['version']}"
            )
        found_files.append(lf)

    for fn in sorted(os.listdir(pdir)):
        up = fn.upper()
        if any(up.startswith(pre) for pre in LICENSE_FILE_PREFIXES):
            full = os.path.join(pdir, fn)
            if os.path.isfile(full) and fn not in found_files:
                found_files.append(fn)

    if found_files:
        texts = [(fn, read_normalized(os.path.join(pdir, fn))) for fn in found_files]
        return ([(fn, t) for fn, t in texts if t], False)

    name = pkg["name"]
    lic = pkg.get("license") or ""
    if name not in MISSING_FILE_FALLBACKS:
        raise RuntimeError(
            f"No license/notice file found for {name} {pkg['version']} (declared license: {lic!r})"
        )
    expected_spdx, header, kinds = MISSING_FILE_FALLBACKS[name]
    if lic != expected_spdx:
        raise RuntimeError(
            f"Fallback license mismatch for {name} {pkg['version']}: expected {expected_spdx!r}, got {lic!r}"
        )

    out: list[tuple[str, str]] = []
    for kind in kinds:
        if kind == "MIT":
            out.append(("LICENSE-MIT (audited fallback)", normalize_text(f"MIT License\n\n{header}\n\n{MIT_BODY}")))
        elif kind == "Apache-2.0":
            out.append(("LICENSE-APACHE (audited fallback)", apache_body))
        elif kind == "BSD-3-Clause":
            out.append(("LICENSE-BSD-3-Clause (audited fallback)", normalize_text(f"{header}\n\n{BSD3_BODY}")))
        elif kind == "Zlib":
            out.append(("LICENSE-ZLIB (audited fallback)", normalize_text(f"zlib License\n\n{header}\n\n{ZLIB_BODY}")))
        else:
            raise RuntimeError(f"Unsupported fallback kind {kind!r} for {name}")
    return (out, True)


def format_source(root: str, pkg: dict) -> str:
    src = pkg.get("source")
    if src is None:
        rel = os.path.relpath(os.path.dirname(pkg["manifest_path"]), root).replace("\\", "/")
        return f"path:{rel}"
    if src.startswith("registry+"):
        return "crates.io"
    if src.startswith("git+"):
        return src.split("#", 1)[0]
    return src


def collect_notices(root: str, linked_nv: list[tuple[str, str]], packages: list[dict]) -> dict:
    by_nv: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for p in packages:
        by_nv[(p["name"], p["version"])].append(p)

    own_present: list[tuple[str, str]] = []
    third_party: list[dict] = []
    for name, ver in sorted(set(linked_nv)):
        matches = by_nv.get((name, ver), [])
        if len(matches) != 1:
            raise RuntimeError(f"Expected unique package for {name} {ver}, found {len(matches)}")
        pkg = matches[0]
        if name in OWN_CRATES:
            own_present.append((name, ver))
        else:
            third_party.append(pkg)

    apache_body = load_canonical_apache(root)
    license_counts: Counter[str] = Counter()
    mpl_hits: list[str] = []
    disallowed_hits: list[str] = []
    crate_records: list[dict] = []
    text_groups: dict[str, list[str]] = defaultdict(list)
    fallback_crates: list[str] = []

    for pkg in sorted(third_party, key=lambda p: (p["name"], p["version"])):
        name = pkg["name"]
        ver = pkg["version"]
        lic = pkg.get("license")
        lf = pkg.get("license_file")
        if lic:
            ok, bad, atoms = check_spdx_expression(lic)
            if not ok:
                disallowed_hits.append(f"{name} {ver}: {lic!r} (disallowed: {sorted(bad)})")
            if "MPL-2.0" in atoms:
                mpl_hits.append(f"{name} {ver}: {lic}")
            lic_label = lic
        elif lf:
            # Explicit license_file without SPDX expression is disallowed unless audited.
            disallowed_hits.append(f"{name} {ver}: license_file={lf!r} without SPDX expression")
            lic_label = f"FILE:{lf}"
        else:
            disallowed_hits.append(f"{name} {ver}: <missing license metadata>")
            lic_label = "<missing>"

        license_counts[lic_label] += 1
        texts, used_fallback = find_crate_license_texts(pkg, apache_body)
        if not texts:
            raise RuntimeError(f"Empty license file(s) for {name} {ver}")
        if used_fallback:
            fallback_crates.append(f"{name} {ver} ({lic_label})")

        for file_label, body in texts:
            text_groups[body].append(f"{name} {ver} ({lic_label}; {file_label})")

        crate_records.append({
            "name": name,
            "version": ver,
            "license": lic_label,
            "source": format_source(root, pkg),
            "pkg": pkg,
        })

    if disallowed_hits:
        raise RuntimeError(
            "Disallowed or missing license metadata:\n  " + "\n  ".join(disallowed_hits)
        )
    if mpl_hits:
        print(
            "WARNING: MPL-2.0 license detected in linked crates:\n  " + "\n  ".join(mpl_hits),
            file=sys.stderr,
        )

    return {
        "own_present": own_present,
        "third_party": crate_records,
        "license_counts": license_counts,
        "text_groups": text_groups,
        "mpl_hits": mpl_hits,
        "fallback_crates": fallback_crates,
    }


def render_notices_document(root: str, data: dict) -> str:
    sep = "=" * 78
    subsep = "-" * 78
    third_party = data["third_party"]
    own_present = data["own_present"]
    license_counts = data["license_counts"]
    text_groups = data["text_groups"]

    ratex_pkg = next((r["pkg"] for r in third_party if r["name"] == "ratex-katex-fonts"), None)
    if ratex_pkg is None:
        raise RuntimeError("ratex-katex-fonts not found among linked crates")
    ratex_fonts_dir = os.path.join(os.path.dirname(ratex_pkg["manifest_path"]), "fonts")
    katex_notice = read_normalized(os.path.join(ratex_fonts_dir, "FONT_NOTICE.txt"))
    katex_ofl = read_normalized(os.path.join(ratex_fonts_dir, "OFL.txt"))

    lines: list[str] = []
    lines.append("Marklore Gate — Third-Party Software and Font Notices")
    lines.append("")
    lines.append(
        "Generated offline by scripts/notices.sh from Cargo.lock, cargo metadata, "
        "cargo tree (-p marklore-gate and -p marklore-ai --target x86_64-pc-windows-msvc -e normal,no-proc-macro),"
    )
    lines.append(
        "vendored modification notes, and bundled/on-demand font license files."
    )
    lines.append(
        f"Linked crates: {len(own_present) + len(third_party)} total "
        f"({len(own_present)} workspace marklore-* crates, {len(third_party)} third-party crates)."
    )
    lines.append("")
    lines.append("Third-party crate counts by declared SPDX expression:")
    for expr, count in sorted(license_counts.items(), key=lambda kv: (-kv[1], kv[0])):
        lines.append(f"  {count:3d}  {expr}")

    # Section 1: Vendored Code & Modification Notices (Apache-2.0 section 4(b))
    lines.extend(["", sep, "SECTION 1: VENDORED CODE AND MODIFICATION NOTICES (Apache-2.0 s.4(b) & MIT)", sep, ""])
    lines.append(
        "Adapted upstream code snippets and design attributions are additionally listed in THIRD_PARTY.md."
    )
    lines.append("")
    for name, spdx in [
        ("gpui-fast", "Apache-2.0"),
        ("gpui-fast-windows", "Apache-2.0"),
        ("gpui-fast-d3d11", "Apache-2.0"),
        ("ondine-compiler", "MIT"),
    ]:
        crate = os.path.join(root, "vendor", name)
        with open(os.path.join(crate, "Cargo.toml"), encoding="utf-8") as manifest:
            version = re.search(r'^version = "([^"]+)"', manifest.read(), re.MULTILINE).group(1)
        lines.append(f"vendor/{name} ({name} {version}, {spdx})")
        lines.append(subsep)
        lines.append(read_normalized(os.path.join(crate, "LICENSE")))
        lines.append("")

    lines.append("Modification notes (vendor/PATCHES.md, per Apache-2.0 section 4(b)):")
    lines.append(subsep)
    lines.append(read_normalized(os.path.join(root, "vendor/PATCHES.md")))

    # Section 2: Fonts
    lines.extend(["", sep, "SECTION 2: FONTS (SIL OPEN FONT LICENSE 1.1)", sep, ""])
    lines.append("2A. KaTeX Math Fonts (embedded in marklore-gate via ratex-katex-fonts 0.1.16)")
    lines.append(subsep)
    lines.append("Copyright (c) 2009-2010 Design Science, Inc.")
    lines.append("Copyright (c) 2014-2018 Khan Academy")
    lines.append("Reserved Font Names: KaTeX_* (20 TrueType font files in ratex-katex-fonts/fonts/)")
    lines.append("")
    lines.append(katex_notice)
    lines.append("")
    lines.append(katex_ofl)
    lines.append("")
    lines.append("2B. Desktop and Export Fonts (assets/fonts/OFL-*.txt)")
    lines.append(subsep)
    for fname, role in sorted(FONT_ROLES, key=lambda item: item[0]):
        fpath = os.path.join(root, "assets", "fonts", fname)
        if not os.path.isfile(fpath):
            raise RuntimeError(f"Expected font license file missing: {fpath}")
        lines.append(f"assets/fonts/{fname} — {role}")
        lines.append(subsep)
        lines.append(read_normalized(fpath))
        lines.append("")

    # Section 3: Linked Rust Crates
    lines.extend(["", sep, "SECTION 3: LINKED THIRD-PARTY RUST CRATES", sep, ""])
    lines.append("3A. Sorted Crate Index:")
    for rec in third_party:
        lines.append(f"  {rec['name']} {rec['version']} | {rec['license']} | {rec['source']}")

    sorted_groups = sorted(
        text_groups.items(),
        key=lambda kv: (-len(kv[1]), sorted(kv[1])[0], hashlib.sha256(kv[0].encode("utf-8")).hexdigest()),
    )
    lines.append("")
    lines.append(f"3B. License Texts Grouped by Identical Text ({len(sorted_groups)} unique texts):")
    for idx, (body, members) in enumerate(sorted_groups, start=1):
        sorted_members = sorted(members)
        lines.extend(["", subsep, f"[Group {idx}/{len(sorted_groups)}] Covers {len(sorted_members)} crate notice(s):", ""])
        for m in sorted_members:
            lines.append(f"  - {m}")
        lines.extend(["", body])

    return "\n".join(lines) + "\n"


def parse_tree_file(tree_path: str) -> list[tuple[str, str]]:
    linked: list[tuple[str, str]] = []
    with open(tree_path, "r", encoding="utf-8") as fh:
        for raw in fh:
            parts = raw.strip().split()
            if len(parts) >= 2:
                linked.append((parts[0], parts[1].lstrip("v")))
    return linked


def main(argv: list[str]) -> int:
    if len(argv) != 5:
        print("Usage: notices.py <repo_root> <tree_file> <metadata_json> <output_file>", file=sys.stderr)
        return 2
    _, root, tree_path, meta_path, out_path = argv
    linked = parse_tree_file(tree_path)
    with open(meta_path, "r", encoding="utf-8") as fh:
        meta = json.load(fh)
    data = collect_notices(root, linked, meta["packages"])
    rendered = render_notices_document(root, data)
    with open(out_path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(rendered)
    print(
        f"notices: wrote {out_path} ({len(data['third_party'])} third-party crates, "
        f"{len(data['text_groups'])} unique license texts, "
        f"{len(data['fallback_crates'])} audited fallback crates)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
