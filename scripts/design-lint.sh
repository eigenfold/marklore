#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SRC_DIR="$REPO_ROOT/crates/marklore-gate/src"
BASELINE_FILE="$SCRIPT_DIR/design-lint-baseline.txt"
QUIET=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dir)
      SRC_DIR="$2"
      shift 2
      ;;
    --baseline)
      BASELINE_FILE="$2"
      shift 2
      ;;
    --quiet)
      QUIET=1
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--dir <src-dir>] [--baseline <file|none>] [--quiet]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

# Token/icon modules and true note-body/non-chrome modules excluded from chrome lint.
is_skipped_module() {
  case "$1" in
    theme.rs|shell_style.rs|icons.rs) return 0 ;;
    editor.rs|textblock.rs|sections.rs|formula.rs|rawdraw.rs|codeedit.rs|blockdraw.rs|quoteedit.rs|detailsedit.rs|mathedit.rs|propcard.rs|images.rs|htmlstyle.rs|highlight.rs|tablecell.rs|tablewidths.rs|words.rs|smooth_scroll.rs|scroll_trace.rs|diagram.rs|undo.rs) return 0 ;;
    *) return 1 ;;
  esac
}

if [[ ! -d "$SRC_DIR" ]]; then
  echo "Source directory not found: $SRC_DIR" >&2
  exit 2
fi

TOTAL=0
SUMMARY=""

while IFS= read -r file; do
  # Path under src/ (a split module shows as dir/file.rs); the skip list
  # names top-level modules, so a file in dir/ follows dir.rs.
  base="${file#"$SRC_DIR"/}"
  top="$base"; [[ "$base" == */* ]] && top="${base%%/*}.rs"
  if is_skipped_module "$top"; then
    continue
  fi

  awk_out="$(awk -v fname="$base" '
    function trim(s) {
      sub(/^[ \t\r\n]+/, "", s)
      sub(/[ \t\r\n]+$/, "", s)
      return s
    }
    BEGIN {
      count = 0
      pending_cfg_test = 0
    }
    {
      raw = $0
      sub(/\r$/, "", raw)
      if (raw ~ /^[ \t]*#\[cfg\(test\)\]/) {
        pending_cfg_test = 1
        next
      }
      code = raw
      sub(/\/\/.*$/, "", code)
      if (trim(code) == "") {
        next
      }
      if (pending_cfg_test) {
        pending_cfg_test = 0
        if (code ~ /^[ \t]*(pub(\([a-z]+\))?[ \t]+)?mod[ \t]+/) {
          exit
        }
      }

      # 1. Color literals (rgb/rgba/hsla or hex string)
      if (code ~ /(^|[^a-zA-Z0-9_])(rgb|rgba|hsla)\(/ || code ~ /"#[0-9a-fA-F]{3,8}"/) {
        count++
        printf "%s:%d [color]: %s\n", fname, NR, trim(raw)
      }

      # 2. Font-name literals
      if (code ~ /(Microsoft YaHei|Segoe UI|Consolas|Inter Variable|Noto Sans|PingFang|JetBrains Mono)/ || code ~ /\.font_family\(/) {
        count++
        printf "%s:%d [font]: %s\n", fname, NR, trim(raw)
      }

      # 3. Radius literals
      if (code ~ /\.rounded(_[a-z]+)?\(px\([0-9]/) {
        count++
        printf "%s:%d [radius]: %s\n", fname, NR, trim(raw)
      }

      # 4. Shadow literals
      if (code ~ /BoxShadow[ \t]*\{/ || code ~ /\.shadow_(2xs|xs|sm|md|lg|xl)\(/) {
        count++
        printf "%s:%d [shadow]: %s\n", fname, NR, trim(raw)
      }

      # 5. Duration literals
      if (code ~ /Duration::from_(millis|secs|secs_f32|secs_f64)\([0-9]/) {
        count++
        printf "%s:%d [duration]: %s\n", fname, NR, trim(raw)
      }

      # 6. Off-grid px(...) literals (excluding rounded(px(...)) already counted as radius)
      scan = code
      gsub(/\.rounded(_[a-z]+)?\(px\(-?[0-9]+(\.[0-9]*)?\)\)/, "", scan)
      off_hit = 0
      while (match(scan, /px\(-?[0-9]+(\.[0-9]*)?\)/)) {
        tok = substr(scan, RSTART + 3, RLENGTH - 4)
        scan = substr(scan, RSTART + RLENGTH)
        val = tok + 0.0
        aval = val < 0 ? -val : val
        ival = int(aval + 0.000001)
        frac = aval - ival
        if (frac < 0) frac = -frac
        if (frac > 0.0001) {
          off_hit = 1
          break
        }
        if (ival > 2 && ival != 999 && (ival % 4) != 0) {
          off_hit = 1
          break
        }
      }
      if (off_hit) {
        count++
        printf "%s:%d [off-grid]: %s\n", fname, NR, trim(raw)
      }
    }
    END {
      printf "__COUNT__:%d\n", count
    }
  ' "$file")"

  file_count="$(printf '%s\n' "$awk_out" | awk -F: '/^__COUNT__:/ { print $2 }')"
  hits="$(printf '%s\n' "$awk_out" | grep -v '^__COUNT__:' || true)"
  if [[ "$QUIET" -eq 0 && -n "$hits" ]]; then
    printf '%s\n' "$hits"
  fi
  TOTAL=$((TOTAL + file_count))
  SUMMARY="${SUMMARY}$(printf '  %-20s %d\n' "$base" "$file_count")"$'\n'
done < <(LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort)

# Hard check, outside the ratchet: a 2 px border is spelled only in
# shell_style.rs (`focus::ring`, `frame_2`), so focus stays one light style.
# Allowed: the dashed image drop zone (not a focus indicator).
border2_allowed() {
  case "$1" in
    imginsert.rs) echo 1 ;;
    *) echo 0 ;;
  esac
}

BORDER2_FAIL=0
while IFS= read -r file; do
  base="${file#"$SRC_DIR"/}"
  [[ "$base" == "shell_style.rs" ]] && continue
  n="$(sed -e 's://.*$::' "$file" | { grep -o 'border_2()' || true; } | wc -l | tr -d ' ')"
  allowed="$(border2_allowed "$base")"
  if [[ "$n" -gt "$allowed" ]]; then
    echo "$base: [border-2] $n use(s) of border_2() (allowed $allowed); use focus::ring or frame_2" >&2
    BORDER2_FAIL=1
  fi
done < <(LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort)

# Hard check, outside the ratchet and across ALL modules (including body
# modules): text size literals belong exclusively in shell_style.rs.
TEST_ONLY_LIST="$(mktemp)"
RS_LIST="$(mktemp)"
TS_LIST="$(mktemp)"
trap 'rm -f "$TEST_ONLY_LIST" "$RS_LIST" "$TS_LIST"' EXIT

LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' -print0 > "$RS_LIST"
if [[ -s "$RS_LIST" ]]; then
  xargs -0 awk -v root="$SRC_DIR" '
  function norm_path(p,    parts, out, n, k, i, part, res) {
    n = split(p, parts, "/")
    k = 0
    for (i = 1; i <= n; i++) {
      part = parts[i]
      if (part == "" || part == ".") continue
      if (part == "..") {
        if (k > 0) k--
      } else {
        out[++k] = part
      }
    }
    res = ""
    for (i = 1; i <= k; i++) res = (res == "" ? out[i] : res "/" out[i])
    return res
  }
  function dirname_of(p,    s) {
    s = p
    if (sub(/\/[^\/]+$/, "", s)) return s
    return ""
  }
  function basename_of(p,    s) {
    s = p
    sub(/^.*\//, "", s)
    return s
  }
  FNR == 1 {
    rel = FILENAME
    if (index(rel, root "/") == 1) rel = substr(rel, length(root) + 2)
    cur_rel = norm_path(rel)
    cur_dir = dirname_of(cur_rel)
    cur_stem = basename_of(cur_rel)
    sub(/\.rs$/, "", cur_stem)
    in_top = 1
    in_cfg_test = 0
    mod_path = ""
  }
  {
    raw = $0
    sub(/\r$/, "", raw)
    sub(/\/\/.*$/, "", raw)
    line = raw
    sub(/^[ \t]+/, "", line)
    sub(/[ \t]+$/, "", line)
    if (line == "") next
    if (in_top) {
      if (line ~ /^#!\[cfg\((all\()?test[,)]/) {
        print cur_rel
        in_top = 0
      } else if (line !~ /^#!\[/) {
        in_top = 0
      }
    }
    if (line ~ /^#\[cfg\((all\()?test[,)]/) {
      in_cfg_test = 1
      mod_path = ""
      next
    }
    if (in_cfg_test) {
      if (line ~ /^#\[path[ \t]*=[ \t]*"[^"]+"\]/) {
        p = line
        sub(/^#\[path[ \t]*=[ \t]*"/, "", p)
        sub(/".*$/, "", p)
        mod_path = p
        next
      }
      if (line ~ /^#\[/) next
      if (line ~ /^(pub(\([^)]*\))?[ \t]+)?mod[ \t]+[A-Za-z_][A-Za-z0-9_]*[ \t]*;/) {
        m = line
        sub(/^(pub(\([^)]*\))?[ \t]+)?mod[ \t]+/, "", m)
        sub(/[ \t]*;.*$/, "", m)
        if (mod_path != "") {
          target = (cur_dir == "" ? mod_path : cur_dir "/" mod_path)
          print norm_path(target)
        } else if (cur_stem == "mod" || cur_stem == "lib" || cur_stem == "main") {
          base_p = (cur_dir == "" ? m : cur_dir "/" m)
          print norm_path(base_p ".rs")
          print norm_path(base_p "/mod.rs")
        } else {
          base_p = (cur_dir == "" ? cur_stem "/" m : cur_dir "/" cur_stem "/" m)
          print norm_path(base_p ".rs")
          print norm_path(base_p "/mod.rs")
        }
      }
      in_cfg_test = 0
      mod_path = ""
    }
  }
' < "$RS_LIST" | sort -u > "$TEST_ONLY_LIST"
else
  : > "$TEST_ONLY_LIST"
fi

TEXT_SIZE_FAIL=0
LC_ALL=C find "$SRC_DIR" -type f -name '*.rs' | LC_ALL=C sort | awk -v root="$SRC_DIR" -v list="$TEST_ONLY_LIST" '
  function norm_path(p,    parts, out, n, k, i, part, res) {
    n = split(p, parts, "/")
    k = 0
    for (i = 1; i <= n; i++) {
      part = parts[i]
      if (part == "" || part == ".") continue
      if (part == "..") {
        if (k > 0) k--
      } else {
        out[++k] = part
      }
    }
    res = ""
    for (i = 1; i <= k; i++) res = (res == "" ? out[i] : res "/" out[i])
    return res
  }
  BEGIN {
    while ((getline t < list) > 0) skip[t] = 1
    close(list)
    skip["shell_style.rs"] = 1
  }
  {
    rel = $0
    if (index(rel, root "/") == 1) rel = substr(rel, length(root) + 2)
    rel = norm_path(rel)
    if (!(rel in skip)) printf "%s\0", $0
  }
' > "$TS_LIST"

if [[ -s "$TS_LIST" ]]; then
  ts_hits="$(xargs -0 awk -v root="$SRC_DIR" '
    function trim(s) {
      sub(/^[ \t\r\n]+/, "", s)
      sub(/[ \t\r\n]+$/, "", s)
      return s
    }
    function is_ident_char(c) {
      return (c ~ /^[A-Za-z0-9_]$/)
    }
    function norm_compact(s,    n, i, ch, prev, nxt, out) {
      gsub(/[ \t]+/, " ", s)
      n = length(s)
      out = ""
      for (i = 1; i <= n; i++) {
        ch = substr(s, i, 1)
        if (ch == " ") {
          prev = (out == "" ? "" : substr(out, length(out), 1))
          nxt = (i < n ? substr(s, i + 1, 1) : "")
          if (is_ident_char(prev) && is_ident_char(nxt)) out = out " "
        } else {
          out = out ch
        }
      }
      return out
    }
    function is_num_lit(e) {
      return (e ~ /^-?[0-9]+(\.[0-9]*)?([fF](32|64))?$/)
    }
    function is_num_expr(e,    t, n, i, tok, ok) {
      e = trim(e)
      if (e == "") return 0
      # Strip type casts like `as f32` (preserving word boundaries) and parens/operators.
      gsub(/[()+\-*\/]/, " ", e)
      while (gsub(/(^|[ \t])as[ \t]+(f32|f64|u8|u16|u32|u64|usize|i8|i16|i32|i64|isize)([ \t]|$)/, " ", e)) {}
      n = split(e, t, /[ \t]+/)
      ok = 0
      for (i = 1; i <= n; i++) {
        tok = t[i]
        if (tok == "") continue
        if (is_num_lit(tok) || (tok in num_const) || (tok in num_var)) {
          ok = 1
        } else {
          return 0
        }
      }
      return ok
    }
    function is_px_expr(e,    inner) {
      e = trim(e)
      if (e in px_const || e in px_var) return 1
      if (e ~ /^(gpui::)?px\(.*\)$/) {
        inner = e
        sub(/^(gpui::)?px\(/, "", inner)
        sub(/\)$/, "", inner)
        return is_num_expr(inner)
      }
      return 0
    }
    function strip_strings_and_comments(s,    n, i, c, c2, prev, k, h, j, ok, out) {
      out = ""
      n = length(s)
      i = 1
      while (i <= n) {
        if (in_blk > 0) {
          c2 = substr(s, i, 2)
          if (c2 == "/*") { in_blk++; i += 2; continue }
          if (c2 == "*/") { in_blk--; i += 2; continue }
          i++; continue
        }
        if (in_str) {
          c = substr(s, i, 1)
          if (esc) { esc = 0 }
          else if (c == "\\") { esc = 1 }
          else if (c == "\"") { in_str = 0 }
          i++; continue
        }
        if (in_raw) {
          c = substr(s, i, 1)
          if (c == "\"") {
            ok = 1
            for (j = 1; j <= raw_hashes; j++) {
              if (substr(s, i + j, 1) != "#") { ok = 0; break }
            }
            if (ok) { in_raw = 0; i += 1 + raw_hashes; continue }
          }
          i++; continue
        }
        c2 = substr(s, i, 2)
        if (c2 == "//") break
        if (c2 == "/*") { in_blk = 1; i += 2; continue }
        c = substr(s, i, 1)
        prev = (i > 1) ? substr(s, i - 1, 1) : ""
        if (prev !~ /[A-Za-z0-9_]/) {
          k = 0
          if (c == "r") k = i + 1
          else if (c2 == "br" || c2 == "cr") k = i + 2
          if (k > 0) {
            h = 0
            while (substr(s, k + h, 1) == "#") h++
            if (substr(s, k + h, 1) == "\"") {
              in_raw = 1; raw_hashes = h; out = out "\"\""; i = k + h + 1; continue
            }
          }
        }
        if (c == "\"") { in_str = 1; esc = 0; out = out "\"\""; i++; continue }
        if (c == "\047") {
          if (substr(s, i, 2) == "\047\\") {
            i += 2
            if (i <= n) i++
            while (i <= n && substr(s, i, 1) != "\047") i++
            out = out "\047 \047"; i++; continue
          } else if (i + 2 <= n && substr(s, i + 2, 1) == "\047") {
            out = out "\047 \047"; i += 3; continue
          }
        }
        out = out c
        i++
      }
      esc = 0
      return out
    }
    function brace_delta(s,    k, ch, d) {
      d = 0
      for (k = 1; k <= length(s); k++) {
        ch = substr(s, k, 1)
        if (ch == "{") d++
        else if (ch == "}") d--
      }
      return d
    }
    function extract_arg(args, want_ix,    k, ch, pd, br, bc, arg_ix, out) {
      pd = 0; br = 0; bc = 0; arg_ix = 1; out = ""
      for (k = 1; k <= length(args); k++) {
        ch = substr(args, k, 1)
        if (ch == "(") { pd++; if (arg_ix == want_ix) out = out ch }
        else if (ch == ")") {
          if (pd == 0 && br == 0 && bc == 0) break
          pd--; if (arg_ix == want_ix) out = out ch
        } else if (ch == "[") { br++; if (arg_ix == want_ix) out = out ch }
        else if (ch == "]") { br--; if (arg_ix == want_ix) out = out ch }
        else if (ch == "{") { bc++; if (arg_ix == want_ix) out = out ch }
        else if (ch == "}") {
          if (pd == 0 && br == 0 && bc == 0) break
          bc--; if (arg_ix == want_ix) out = out ch
        } else if (ch == "," && pd == 0 && br == 0 && bc == 0) {
          arg_ix++
          if (arg_ix > want_ix) break
        } else if (arg_ix == want_ix) {
          out = out ch
        }
      }
      return (arg_ix >= want_ix) ? out : ""
    }
    function extract_struct_field(body, field,    k, ch, pd, br, bc, part, parts, np, i, fval) {
      pd = 0; br = 0; bc = 0; part = ""; np = 0
      for (k = 1; k <= length(body); k++) {
        ch = substr(body, k, 1)
        if (ch == "(") { pd++; part = part ch }
        else if (ch == ")") { pd--; part = part ch }
        else if (ch == "[") { br++; part = part ch }
        else if (ch == "]") { br--; part = part ch }
        else if (ch == "{") { bc++; part = part ch }
        else if (ch == "}") {
          if (pd == 0 && br == 0 && bc == 0) break
          bc--; part = part ch
        } else if (ch == "," && pd == 0 && br == 0 && bc == 0) {
          parts[++np] = part
          part = ""
        } else {
          part = part ch
        }
      }
      if (part != "") parts[++np] = part
      for (i = 1; i <= np; i++) {
        fval = trim(parts[i])
        if (index(fval, field ":") == 1) {
          return trim(substr(fval, length(field) + 2))
        }
      }
      return ""
    }
    function check_line(s, raw, lno,    arg, name, rhs, hit, tmp, compact) {
      # Track const definitions (numeric or px).
      tmp = trim(s)
      if (tmp ~ /^(pub(\([^)]*\))?[ \t]+)?const[ \t]+[A-Za-z_][A-Za-z0-9_]*([ \t]*:[^=]+)?[ \t]*=[^;]+;/) {
        name = tmp
        sub(/^(pub(\([^)]*\))?[ \t]+)?const[ \t]+/, "", name)
        sub(/[ \t:=].*$/, "", name)
        rhs = tmp
        sub(/^[^=]+=[ \t]*/, "", rhs)
        sub(/[ \t]*;.*$/, "", rhs)
        if (is_num_expr(rhs)) {
          num_const[name] = 1
          delete px_const[name]
        } else if (is_px_expr(rhs)) {
          px_const[name] = 1
          delete num_const[name]
        }
      }
      # Reset function-local vars at each non-test top-level fn.
      if (s ~ /^(pub(\([^)]*\))?[ \t]+)?(async[ \t]+)?(unsafe[ \t]+)?fn[ \t]+[A-Za-z_][A-Za-z0-9_]*/) {
        delete num_var
        delete px_var
      }
      # Track local let definitions anywhere on the line (including after `{` or `;`).
      let_scan = s
      while (match(let_scan, /(^|[{;])[ \t]*let[ \t]+(mut[ \t]+)?[A-Za-z_][A-Za-z0-9_]*([ \t]*:[^=;]+)?[ \t]*=[^;]+;/)) {
        stmt = substr(let_scan, RSTART, RLENGTH)
        let_scan = substr(let_scan, RSTART + RLENGTH)
        sub(/^[{;]?[ \t]*let[ \t]+(mut[ \t]+)?/, "", stmt)
        name = stmt
        sub(/[ \t:=].*$/, "", name)
        rhs = stmt
        sub(/^[^=]+=[ \t]*/, "", rhs)
        sub(/[ \t]*;.*$/, "", rhs)
        if (is_num_expr(rhs)) {
          num_var[name] = 1
          delete px_var[name]
        } else if (is_px_expr(rhs)) {
          px_var[name] = 1
          delete num_var[name]
        } else {
          delete num_var[name]
          delete px_var[name]
        }
      }

      # Accumulate compact statement window for multi-line calls, preserving word boundaries.
      compact = norm_compact(s)
      if (seen != "" && compact != "" && is_ident_char(substr(seen, length(seen), 1)) && is_ident_char(substr(compact, 1, 1))) {
        seen = seen " " compact
      } else {
        seen = seen compact
      }
      if (length(seen) > 600) seen = substr(seen, length(seen) - 600)

      hit = 0
      # 1. .text_size(<px_expr>) — matches on the line where the size token finishes (even across lines).
      if (match(seen, /\.text_size\(/)) {
        tmp = substr(seen, RSTART + RLENGTH)
        if (index(tmp, ")") > 0) {
          arg = extract_arg(tmp, 1)
          if (is_px_expr(arg)) hit = 1
        }
      }
      # 2. .size = <px_expr>
      if (!hit && match(seen, /\.size=([^;,}]+)/)) {
        tmp = substr(seen, RSTART, RLENGTH)
        sub(/^\.size=/, "", tmp)
        if (is_px_expr(tmp)) hit = 1
      }
      # 3. font_size: <px_expr> or font_size = <px_expr>
      if (!hit && match(seen, /font_size[:=]([^;,}]+)/)) {
        tmp = substr(seen, RSTART, RLENGTH)
        sub(/^font_size[:=]/, "", tmp)
        if (is_px_expr(tmp)) hit = 1
      }
      # 4. Known text-size struct/enum literals only (avoids geometry types like IconSpec { size: px(16.0) }).
      if (!hit && match(seen, /(^|[^A-Za-z0-9_])(TextStyle|Look|MathInput|TemplateInput)\{/)) {
        tmp = substr(seen, RSTART + RLENGTH)
        if (index(tmp, "}") > 0) {
          arg = extract_struct_field(tmp, "size")
          if (arg != "" && is_px_expr(arg)) hit = 1
        }
      }
      if (!hit && match(seen, /(^|[^A-Za-z0-9_])(InputTextSize::Fixed|TypeStep|RowLook)\{/)) {
        tmp = substr(seen, RSTART + RLENGTH)
        if (index(tmp, "}") > 0) {
          arg = extract_struct_field(tmp, "size")
          if (arg != "" && is_num_expr(arg)) hit = 1
        }
      }
      # 5. set_text_style(Some(<num_expr>)) or set_text_style(Some(InputTextSize::Fixed{size:<num_expr>}))
      if (!hit && match(seen, /set_text_style\(Some\(/)) {
        tmp = substr(seen, RSTART + RLENGTH)
        if (index(tmp, ")") > 0) {
          arg = extract_arg(tmp, 1)
          if (is_num_expr(arg)) {
            hit = 1
          } else if (match(arg, /(InputTextSize::)?Fixed\{/)) {
            fbody = substr(arg, RSTART + RLENGTH)
            fval = extract_struct_field(fbody, "size")
            if (fval != "" && is_num_expr(fval)) hit = 1
          }
        }
      }
      # 6. shape_line(a, <px_expr>, ...), shape_text(a, <px_expr>, ...), shape_ui_line(w, s, <px_expr>, ...)
      if (!hit && match(seen, /shape_(line|text)\([^;]*,/)) {
        tmp = substr(seen, RSTART)
        sub(/^shape_(line|text)\(/, "", tmp)
        arg = extract_arg(tmp, 2)
        if (arg != "" && is_px_expr(arg)) hit = 1
      }
      if (!hit && match(seen, /shape_ui_line\([^;]*,/)) {
        tmp = substr(seen, RSTART)
        sub(/^shape_ui_line\(/, "", tmp)
        arg2 = extract_arg(tmp, 2)
        arg3 = extract_arg(tmp, 3)
        if ((arg2 != "" && is_px_expr(arg2)) || (arg3 != "" && is_px_expr(arg3))) hit = 1
      }

      if (hit) {
        printf "%s:%d [text-size]: %s\n", fname, lno, trim(raw)
        seen = ""
      }
      sub(/^.*;/, "", seen)
    }
    FNR == 1 {
      fname = FILENAME
      if (index(fname, root "/") == 1) fname = substr(fname, length(root) + 2)
      skip_mode = ""
      skip_depth = 0
      skip_opened = 0
      in_blk = 0
      in_str = 0
      in_raw = 0
      raw_hashes = 0
      esc = 0
      seen = ""
      delete num_const
      delete px_const
      delete num_var
      delete px_var
    }
    {
      raw = $0
      sub(/\r$/, "", raw)
      code = strip_strings_and_comments(raw)
      line = trim(code)
      if (line == "") next

      if (skip_mode == "body") {
        d = brace_delta(code)
        if (code ~ /\{/) skip_opened = 1
        skip_depth += d
        if (skip_opened && skip_depth <= 0) {
          skip_mode = ""
          skip_depth = 0
          skip_opened = 0
        }
        next
      }
      if (line ~ /^#\[cfg\((all\()?test[,)]/ || line ~ /^#\[test\]$/ || line ~ /^#\[gpui::test([(\]]|$)/) {
        skip_mode = "attr"
        next
      }
      if (skip_mode == "attr") {
        if (line ~ /^#\[/) next
        skip_mode = "head"
      }
      if (skip_mode == "head") {
        if (code ~ /\{/) {
          skip_opened = 1
          skip_depth = brace_delta(code)
          if (skip_depth <= 0) {
            skip_mode = ""
            skip_depth = 0
            skip_opened = 0
          } else {
            skip_mode = "body"
          }
        } else if (line ~ /;$/) {
          skip_mode = ""
        }
        next
      }

      check_line(code, raw, FNR)
    }
  ' < "$TS_LIST")"
  if [[ -n "$ts_hits" ]]; then
    printf '%s\n' "$ts_hits" >&2
    TEXT_SIZE_FAIL=1
  fi
fi

echo "--- Per-file chrome lint counts ---"
printf '%s' "$SUMMARY"
echo "TOTAL: $TOTAL"

if [[ "$BASELINE_FILE" != "none" && -n "$BASELINE_FILE" ]]; then
  if [[ ! -f "$BASELINE_FILE" ]]; then
    echo "Baseline file not found: $BASELINE_FILE" >&2
    exit 1
  fi
  BASELINE="$(tr -d '\r' < "$BASELINE_FILE" | awk -v file="$BASELINE_FILE" '
    /^[ \t]*($|#)/ { next }
    NF != 2 || $2 !~ /^[0-9]+$/ {
      printf "ERROR: %s:%d: invalid baseline line (expected '\''total <N>'\'')\n", file, FNR > "/dev/stderr"
      bad = 1
      next
    }
    ($1 in seen) {
      printf "ERROR: %s:%d: duplicate baseline key '\''%s'\''\n", file, FNR, $1 > "/dev/stderr"
      bad = 1
      next
    }
    {
      val = $2
      sub(/^0+/, "", val)
      if (val == "") val = "0"
      seen[$1] = val
    }
    END {
      if (bad) exit 1
      if (!("total" in seen)) {
        printf "ERROR: %s: missing baseline key '\''total'\''\n", file > "/dev/stderr"
        exit 1
      }
      print seen["total"]
    }
  ')" || exit 1
  echo "BASELINE: $BASELINE"
  if (( 10#$TOTAL > 10#$BASELINE )); then
    echo "FAIL: design lint count ($TOTAL) rose above baseline ($BASELINE)" >&2
    exit 1
  fi
  echo "PASS: design lint count ($TOTAL) <= baseline ($BASELINE)"
fi

if [[ "$BORDER2_FAIL" -ne 0 ]]; then
  echo "FAIL: border_2() outside shell_style.rs" >&2
  exit 1
fi

if [[ "$TEXT_SIZE_FAIL" -ne 0 ]]; then
  echo "FAIL: text size literal outside shell_style.rs" >&2
  exit 1
fi
