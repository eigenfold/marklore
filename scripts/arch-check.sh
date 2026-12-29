#!/usr/bin/env bash
# Mechanical checks for ARCHITECTURE.md. Fails when a rule is broken or a
# budget grows past scripts/arch-baseline.txt; every failure says what to do.
#   bash scripts/arch-check.sh            check
#   bash scripts/arch-check.sh --update   rewrite the baseline (only when nothing grew)
#   ARCH_CHECK_SHOW=1 bash scripts/arch-check.sh   also list the counted core-write, foreign-write and block-render lines
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASE="$ROOT/scripts/arch-baseline.txt"
GATE="$ROOT/crates/marklore-gate/src"
LINE_LIMIT=3000
LINE_SLACK=60   # a file over the limit may grow this much in total above its baseline (bug fixes), never more
UPDATE=0
[[ "${1:-}" == "--update" ]] && UPDATE=1

fail=0
cur="$(mktemp)"
tb="$(mktemp)"
awkf="$(mktemp)"
scan_out="$(mktemp)"
src_list="$(mktemp)"
gate_list="$(mktemp)"
trap 'rm -f "$cur" "$tb" "$awkf" "$scan_out" "$src_list" "$gate_list"' EXIT

say_fail() { echo "ARCH FAIL: $*"; fail=1; }

# Non-test part of a Rust file (drops every #[cfg(test)]-gated `mod` item wherever it sits).
body() {
  awk '
  function scan_mod(line,    n, i, c, c2, prev, h, j, k, ok) {
    n = length(line)
    i = 1
    while (i <= n) {
      if (in_blk > 0) {
        c2 = substr(line, i, 2)
        if (c2 == "/*") { in_blk++; i += 2; continue }
        if (c2 == "*/") { in_blk--; i += 2; continue }
        i++; continue
      }
      if (in_str) {
        c = substr(line, i, 1)
        if (esc) { esc = 0 }
        else if (c == "\\") { esc = 1 }
        else if (c == "\"") { in_str = 0 }
        i++; continue
      }
      if (in_raw) {
        c = substr(line, i, 1)
        if (c == "\"") {
          ok = 1
          for (j = 1; j <= raw_hashes; j++) {
            if (substr(line, i + j, 1) != "#") { ok = 0; break }
          }
          if (ok) { in_raw = 0; i += 1 + raw_hashes; continue }
        }
        i++; continue
      }
      c2 = substr(line, i, 2)
      if (c2 == "//") break
      if (c2 == "/*") { in_blk = 1; i += 2; continue }
      c = substr(line, i, 1)
      prev = (i > 1) ? substr(line, i - 1, 1) : ""
      if (prev !~ /[A-Za-z0-9_]/) {
        k = 0
        if (c == "r") k = i + 1
        else if (c2 == "br" || c2 == "cr") k = i + 2
        if (k > 0) {
          h = 0
          while (substr(line, k + h, 1) == "#") h++
          if (substr(line, k + h, 1) == "\"") {
            in_raw = 1; raw_hashes = h; i = k + h + 1; continue
          }
        }
      }
      if (c == "\"") { in_str = 1; esc = 0; i++; continue }
      if (c == "\047") {
        if (substr(line, i, 2) == "\047\\") {
          i += 2
          if (i <= n) i++
          while (i <= n && substr(line, i, 1) != "\047") i++
          i++; continue
        } else if (i + 2 <= n && substr(line, i + 2, 1) == "\047") {
          i += 3; continue
        }
      }
      if (!seen_open && c == ";") { mode = 0; return }
      if (c == "{") { depth++; seen_open = 1; i++; continue }
      if (c == "}") {
        if (seen_open) {
          depth--
          if (depth == 0) { mode = 0; return }
        }
        i++; continue
      }
      i++
    }
    esc = 0
  }
  BEGIN { mode = 0; buf = ""; depth = 0; seen_open = 0; in_blk = 0; in_str = 0; in_raw = 0; raw_hashes = 0; esc = 0 }
  {
    if (mode == 2) { scan_mod($0); next }
    if (mode == 1) {
      if ($0 ~ /^[[:space:]]*$/ || $0 ~ /^[[:space:]]*\/\// || $0 ~ /^[[:space:]]*#\[/ || $0 ~ /^[[:space:]]*\/\*.*\*\/[[:space:]]*$/) {
        buf = buf "\n" $0
        next
      }
      if ($0 ~ /^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?mod[[:space:]]+[A-Za-z_][A-Za-z0-9_]*/) {
        buf = ""; mode = 2; depth = 0; seen_open = 0; in_blk = 0; in_str = 0; in_raw = 0; raw_hashes = 0; esc = 0
        scan_mod($0)
        next
      }
      print buf
      buf = ""
      mode = 0
    }
    if ($0 ~ /^[[:space:]]*#\[cfg\(test\)\][[:space:]]*(\/\/.*)?$/) {
      mode = 1
      buf = $0
      next
    }
    if ($0 ~ /^[[:space:]]*#\[cfg\(test\)\][[:space:]]+(pub(\([^)]*\))?[[:space:]]+)?mod[[:space:]]+[A-Za-z_][A-Za-z0-9_]*/) {
      line = $0
      sub(/^[[:space:]]*#\[cfg\(test\)\][[:space:]]+/, "", line)
      mode = 2; depth = 0; seen_open = 0; in_blk = 0; in_str = 0; in_raw = 0; raw_hashes = 0; esc = 0
      scan_mod(line)
      next
    }
    print
  }
  END { if (mode == 1 && buf != "") print buf }
  ' "$1"
}

# ---- Layers (hard rules, no baseline) ---------------------------------------
for c in marklore-core marklore-index marklore-ai marklore-math; do
  if grep -qE '^\s*gpui' "$ROOT/crates/$c/Cargo.toml" || grep -rqE '\bgpui(_fast)?::' "$ROOT/crates/$c/src" 2>/dev/null; then
    say_fail "crates/$c depends on GPUI. Logic crates stay UI-free (ARCHITECTURE.md \"Layers\"): move the UI part into crates/marklore-gate and pass plain data across."
  fi
done
if grep -qE '^\s*marklore-' "$ROOT/crates/marklore-core/Cargo.toml"; then
  say_fail "crates/marklore-core depends on another marklore crate. Core is the bottom layer (ARCHITECTURE.md \"Layers\"): move the shared code into core or invert the call."
fi
# The crate map in ARCHITECTURE.md#Map is drawn from the Cargo manifests (scripts/arch-map.pl).
if [[ -f "$ROOT/scripts/arch-map.pl" ]] && ! perl "$ROOT/scripts/arch-map.pl" --check; then
  say_fail "ARCHITECTURE.md#Map is out of date. Run: perl scripts/arch-map.pl --write"
fi

# ---- Budgets (baseline may only shrink) -------------------------------------
# File size: non-test lines of every crate source file over the limit.
if ! find "$ROOT/crates" -name '*.rs' -path '*/src/*' > "$src_list"; then
  say_fail "source file listing failed"
else
  while IFS= read -r f; do
    if ! body "$f" > "$tb"; then
      say_fail "body scan failed on ${f#$ROOT/}"
      continue
    fi
    n=$(wc -l < "$tb" | tr -d ' ')
    rel="${f#$ROOT/}"
    if (( 10#$n > LINE_LIMIT )); then
      echo "lines:$rel $n" >> "$cur" || { say_fail "failed to record lines:$rel"; }
    fi
  done < "$src_list"
fi

# God objects: files carrying `impl Editor` / `impl Shell` (also by path, `impl crate::shell::Shell`),
# and their pub fields.
count_impl_files() { grep -rlE "^impl(<[^>]*>)? ([A-Za-z_][A-Za-z0-9_]*::)*$1( |\{|$)" "$GATE" --include='*.rs' | wc -l | tr -d ' '; }
# Any visibility (`pub`, `pub(crate)`, `pub(in ...)`), attributes on the same line, raw names,
# and a visibility alone on its line with the field below it (comments and attributes between).
count_pub_fields() {
  awk -v name="$2" '
    !on && $0 ~ ("^(pub(\\([^)]*\\))?[[:space:]]+)?struct[[:space:]]+" name "([[:space:]]|<|\\{|$)") { on = 1; next }
    !on { next }
    /^}/ { exit }
    /^[[:space:]]+(#\[[^]]*\][[:space:]]*)*pub(\([^)]*\))?[[:space:]]+(r#)?[A-Za-z_][A-Za-z0-9_]*[[:space:]]*:/ { n++; vis = 0; next }
    /^[[:space:]]+(#\[[^]]*\][[:space:]]*)*pub(\([^)]*\))?[[:space:]]*(\/\/.*)?$/ { vis = 1; next }
    vis && /^[[:space:]]*((#\[[^]]*\][[:space:]]*)+|\/\/.*|\/\*.*\*\/[[:space:]]*)?$/ { next }
    vis && /^[[:space:]]*(#\[[^]]*\][[:space:]]*)*(r#)?[A-Za-z_][A-Za-z0-9_]*[[:space:]]*:/ { n++ }
    { vis = 0 }
    END { print n + 0 }' "$1"
}
echo "impl-files:Editor $(count_impl_files Editor)" >> "$cur"
echo "impl-files:Shell $(count_impl_files Shell)" >> "$cur"
echo "pub-fields:Editor $(count_pub_fields "$GATE/editor.rs" Editor)" >> "$cur"
echo "pub-fields:Shell $(count_pub_fields "$GATE/shell.rs" Shell)" >> "$cur"

# Side effects: direct disk writes in the UI crate (non-test code).
WRITE_RE='fs::write|File::create|OpenOptions::new|fs::rename|fs::remove_file|fs::remove_dir|fs::copy|fs::create_dir'
# Core's writing functions (notes, tree, assets). Their channel is the tree-op
# queue (treedialogs/queue.rs), which is not counted. A line counts when it calls
# one (also through a `use ... as` alias, single- or multi-line, or one
# re-exported with `pub use ... as` anywhere in the gate) or names one without
# calling it (by path `ops::save_note` or by bare name `.map(save_note)`).
# Comments and string literals do not count.
CORE_WRITE_NAMES='save_note[a-z_]*|save_new_or_existing_note[a-z_]*|create_file_atomic_no_replace[a-z_]*|create_folder[a-z_]*|create_index|create_entry_with_template|recycle_[a-z_]+|trash_entry|rewrite_note|rename_no_replace|execute_(tree_move|library_move|library_rename|saved_heading_rename|unify)[a-z_]*|undo_last_move[a-z_]*|apply_index_repair|recover_case_rename_temps|import_image[a-z_]*'
CORE_WRITE_CHANNEL="$GATE/treedialogs/queue.rs"

# Ownership: fields with one owner that other files write. Editor's `dirty` and
# `doc_rev` change only in `editor-state` (AGENTS.md#Mechanism Owners:
# editor.rs, editor_savebase.rs); ModeState's pane and Source sync state only in
# `mode-state` (modes.rs: `set_last_pane`, `mark_source_pending`,
# `source_synced`). A write counts through a receiver that is an editor: named
# like one (e, this, ed*, editor*, *_ed, *_editor, also at the end of a path such
# as `self.editor.dirty`), typed as one (`x: &mut Editor`, `x: Entity<Editor>`),
# the closure parameter of `update` on an editor entity, a `let` / `if let` /
# `while let` / `let ... else` binding from any of these, or a simple return
# value of a counted type; each binding lasts for its closure, function, `if`
# or block. `self.` counts inside `impl Editor` (and trait impls for Editor)
# only. ModeState fields count through `.modes.`, `let` / `if let` bindings,
# `m: &mut ModeState`, and simple `ModeState` return values.
#
# One awk program does both counts on the non-test body of a file, read twice:
# pass 1 collects import aliases and local fn return types, pass 2 counts. With
# mode=scan it reads many files once and prints `pub use ... as` aliases and
# unambiguous `pub fn` return types of counted types.
ANALYZE_AWK='
# Code part of a line: comments dropped, string and char literals emptied; the
# state carries over lines (block comments, multi-line and raw strings).
function code_of(line,    out, n, i, c, c2, rest, h, j, ok) {
  if (!s_blk && !s_str && !s_raw && line !~ /["\047\/]/) return line
  out = ""; n = length(line); i = 1
  while (i <= n) {
    rest = substr(line, i)
    if (s_blk > 0) {
      if (!match(rest, /\/\*|\*\//)) break
      if (substr(rest, RSTART, 2) == "/*") s_blk++; else s_blk--
      i += RSTART + 1; continue
    }
    if (s_str) {
      if (!match(rest, /[\\"]/)) break
      if (substr(rest, RSTART, 1) == "\\") { i += RSTART + 1; continue }
      s_str = 0; out = out "\""; i += RSTART; continue
    }
    if (s_raw) {
      if (!match(rest, /"/)) break
      i += RSTART; ok = 1
      for (j = 0; j < s_hash; j++) if (substr(line, i + j, 1) != "#") { ok = 0; break }
      if (ok) { s_raw = 0; out = out "\""; i += s_hash }
      continue
    }
    if (!match(rest, /["\047\/]/)) { out = out rest; break }
    out = out substr(rest, 1, RSTART - 1); i += RSTART - 1
    c = substr(line, i, 1); c2 = substr(line, i, 2)
    if (c2 == "//") break
    if (c2 == "/*") { s_blk = 1; i += 2; continue }
    if (c == "\"") {
      # r"..", r#".."#, br"..", cr"..": raw (no escapes, ends at a quote and as many #)
      if (match(out, /(^|[^A-Za-z0-9_])[bc]?r#*$/)) { h = out; sub(/^.*r/, "", h); s_raw = 1; s_hash = length(h) }
      else s_str = 1
      out = out c; i++; continue
    }
    if (c2 == "\047\\") {
      i += 3
      while (i <= n && substr(line, i, 1) != "\047") i++
      i++; out = out "\047\047"; continue
    }
    if (c == "\047" && i + 2 <= n && substr(line, i + 2, 1) == "\047") { i += 3; out = out "\047\047"; continue }
    out = out c; i++
  }
  return out
}
function trim(s) { gsub(/^[[:space:]]+|[[:space:]]+$/, "", s); return s }
# Both keep RSTART and RLENGTH as they were (callers are inside match loops).
function first_ident(s,    a, b, r) { a = RSTART; b = RLENGTH; match(s, /[A-Za-z_][A-Za-z0-9_]*/); r = substr(s, RSTART, RLENGTH); RSTART = a; RLENGTH = b; return r }
function last_ident(s,    a, b) { a = RSTART; b = RLENGTH; match(s, /[A-Za-z_][A-Za-z0-9_]*[^A-Za-z0-9_]*$/); s = substr(s, RSTART); RSTART = a; RLENGTH = b; return first_ident(s) }
function braces(s,    o, c) { o = gsub(/\{/, "{", s); c = gsub(/\}/, "}", s); return o - c }
function outer_parens_match(s,    n, i, d, c) {
  n = length(s)
  if (n < 2 || substr(s, 1, 1) != "(" || substr(s, n, 1) != ")") return 0
  d = 0
  for (i = 1; i <= n; i++) {
    c = substr(s, i, 1)
    if (c == "(") d++
    else if (c == ")") { d--; if (d == 0) return (i == n) }
  }
  return 0
}
function strip_parens(s) {
  s = trim(s)
  while (outer_parens_match(s)) s = trim(substr(s, 2, length(s) - 2))
  return s
}
function matching_open(s, close_pos, open_ch, close_ch,    i, d, c) {
  d = 0
  for (i = close_pos; i >= 1; i--) {
    c = substr(s, i, 1)
    if (c == close_ch) d++
    else if (c == open_ch) { d--; if (d == 0) return i }
  }
  return 0
}
function first_type_arg(s,    n, i, d, c) {
  n = length(s); d = 0
  for (i = 1; i <= n; i++) {
    c = substr(s, i, 1)
    if (c == "<" || c == "(") d++
    else if (c == ">" || c == ")") { if (d == 0) return substr(s, 1, i - 1); d-- }
    else if (c == "," && d == 0) return substr(s, 1, i - 1)
  }
  return s
}
# Classify a Rust type text as "ed", "md", or "" (unwraps refs and simple
# single-value wrappers like Option/Result/Box/Rc/Arc/Ref/RefMut).
function counted_type(t,    k) {
  for (k = 0; k < 4; k++) {
    t = trim(t)
    sub(/^&[[:space:]]*(\047[A-Za-z_][A-Za-z0-9_]*[[:space:]]+)?(mut[[:space:]]+)?/, "", t)
    t = trim(t)
    if (t ~ /^([A-Za-z_][A-Za-z0-9_]*::)*(Option|Box|Rc|Arc)<.*>$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*(Option|Box|Rc|Arc)</, "", t)
      sub(/>$/, "", t)
      continue
    }
    if (t ~ /^([A-Za-z_][A-Za-z0-9_]*::)*Result<.*,.*>$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*Result</, "", t)
      t = first_type_arg(t)
      continue
    }
    if (t ~ /^([A-Za-z_][A-Za-z0-9_]*::)*(Ref|RefMut)<.*>$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*(Ref|RefMut)</, "", t)
      sub(/>$/, "", t)
      sub(/^\047[A-Za-z_][A-Za-z0-9_]*[[:space:]]*,[[:space:]]*/, "", t)
      continue
    }
    break
  }
  t = trim(t)
  if (t ~ /^([A-Za-z_][A-Za-z0-9_]*::)*((Weak)?Entity<[[:space:]]*([A-Za-z_][A-Za-z0-9_]*::)*Editor[[:space:]]*>|Editor)$/) return "ed"
  if (t ~ /^([A-Za-z_][A-Za-z0-9_]*::)*ModeState$/) return "md"
  return ""
}
# An editor (value or entity) or ModeState by name, or bound as one in this scope.
function is_ed(x) { return x ~ /^(e|this|ed[0-9]*|editor[0-9]*|[a-z0-9_]*_ed[0-9]*|[a-z0-9_]*_editor[0-9]*)$/ || ((x in bk) && bk[x] == "ed") }
function is_ed_ent(x) { return x ~ /^(ed[0-9]*|editor[0-9]*|ed_[a-z0-9_]*|[a-z0-9_]*_ed[0-9]*|[a-z0-9_]*_editor[0-9]*)$/ || ((x in bk) && bk[x] == "ed") }
function is_md(x) { return x == "modes" || ((x in bk) && bk[x] == "md") }
# Bind x as kind ("ed" or "md") from position pos of line s: scope "p" (a
# parameter or if-let: lasts while its closure, if, or function body is open)
# or "l" (a let: lasts until its block closes).
function bind(x, kind, scope, s, pos) {
  if (x == "" || x == "_" || x == "self") return
  bk[x] = kind; bs[x] = scope; bo[x] = 0
  bd[x] = depth + braces(substr(s, 1, pos))
}
function bind_at(x, kind, scope, d) {
  if (x == "" || x == "_" || x == "self") return
  bk[x] = kind; bs[x] = scope; bo[x] = 0; bd[x] = d
}
function collect_aliases(s, pub,    t, m, a, b) {
  t = s
  while (match(t, /[A-Za-z_][A-Za-z0-9_]*[[:space:]]+as[[:space:]]+[A-Za-z_][A-Za-z0-9_]*/)) {
    m = substr(t, RSTART, RLENGTH); t = substr(t, RSTART + RLENGTH)
    a = first_ident(m); b = last_ident(m)
    if (a ~ ("^(" names ")$") || (a in alias) || (a in pub_seen)) {
      if (mode == "scan") {
        alias[b] = 1
        if (pub) pub_seen[b] = 1
      } else {
        alias[b] = 1
      }
    }
  }
}
# What `use` and `type` say counts where it stands: from the brace that opens
# its scope to the one that closes it, in lines above it too. The first pass
# keeps the statements of each scope (0: the file), the second one reads them
# when it comes into the scope.
function keep_names(s) { said[open_scope[scope_top], ++said_n[open_scope[scope_top]]] = s }
function walk_scopes(s,    changed) {
  while (match(s, /[{}]/)) {
    if (substr(s, RSTART, 1) == "{") open_scope[++scope_top] = ++scopes
    if (open_scope[scope_top] in said_n) changed = 1
    if (substr(s, RSTART, 1) == "}" && scope_top > 0) scope_top--
    s = substr(s, RSTART + 1)
  }
  if (changed && pass == 2) read_block_names()
}
# The names that `Block` itself (`block_ty`, a pattern) and its kinds that hold
# content (`block_kind`) have here. In each scope the types come first, until a
# round over its statements finds no more: `use B::List` may stand above
# `use Block as B`.
# Does not track shadowed outer type names or Block::{self as B} group aliases.
function read_block_names(    l, id, k, was) {
  block_ty = "Block"
  for (k in block_kind) delete block_kind[k]
  for (l = 0; l <= scope_top; l++) {
    id = open_scope[l]
    if (!(id in said_n)) continue
    do { was = block_ty; for (k = 1; k <= said_n[id]; k++) collect_block_types(said[id, k]) } while (block_ty != was)
    for (k = 1; k <= said_n[id]; k++) hide_block_kinds(said[id, k])
    for (k = 1; k <= said_n[id]; k++) collect_block_kinds(said[id, k])
  }
}
# A name that an inner `use` brings hides what it meant outside.
function hide_block_kinds(s,    n, i, part) {
  n = split(s, part, /[{},;]/)
  for (i = 1; i <= n; i++) if (part[i] !~ /::[[:space:]]*$/ && part[i] ~ /[A-Za-z_]/) delete block_kind[last_ident(part[i])]
}
function collect_block_types(s,    t, m, name) {
  t = s
  while (match(t, "(^|[^A-Za-z0-9_])(" block_ty ")([[:space:]]+as[[:space:]]+[A-Za-z_][A-Za-z0-9_]*|[[:space:]]*;)")) {
    m = substr(t, RSTART, RLENGTH); t = substr(t, RSTART + RLENGTH)
    name = ""
    if (m ~ /[[:space:]]as[[:space:]]/) name = last_ident(m)
    else if (s ~ /(^|[[:space:]])type[[:space:]]/) { name = s; sub(/^.*type[[:space:]]+/, "", name); name = first_ident(name) }
    if (name != "" && name != "_" && name !~ ("^(" block_ty ")$")) block_ty = block_ty "|" name
  }
}
function collect_block_kinds(s,    t, m, n, i, part, name, as) {
  t = s
  while (match(t, "(^|[^A-Za-z0-9_])(" block_ty ")::[[:space:]]*([{][^{}]*[}]|[*]|[A-Za-z_][A-Za-z0-9_]*([[:space:]]+as[[:space:]]+[A-Za-z_][A-Za-z0-9_]*)?)")) {
    m = substr(t, RSTART, RLENGTH); t = substr(t, RSTART + RLENGTH)
    sub(/^[^A-Za-z0-9_]/, "", m); sub(/^[A-Za-z0-9_]*::/, "", m); gsub(/[{}]/, "", m)
    n = split(m, part, ",")
    for (i = 1; i <= n; i++) {
      name = trim(part[i])
      if (name == "*") { for (as in BLOCK_KINDS) block_kind[as] = as; continue }
      if (name == "") continue
      as = last_ident(name); name = first_ident(name)
      if (name in BLOCK_KINDS) block_kind[as] = name
    }
  }
}
# A line without what its `matches!` calls ask, also where a call goes over lines.
function without_matches(s,    out, i, n, c) {
  out = ""
  while (s != "") {
    if (!asks) {
      if (!match(s, /(^|[^A-Za-z0-9_])matches!\(/)) return out s
      out = out substr(s, 1, RSTART + RLENGTH - 1); s = substr(s, RSTART + RLENGTH); asks = 1
    }
    n = length(s)
    for (i = 1; i <= n && asks; i++) {
      c = substr(s, i, 1)
      if (c == "(") asks++
      else if (c == ")") asks--
    }
    s = asks ? "" : ")" substr(s, i)
  }
  return out
}
function record_fn_ret(name, ret, pub,    k) {
  if (name == "") return
  k = (ret == "" ? "" : counted_type(ret))
  if (mode == "scan") {
    if (!(name in g_fn)) g_fn[name] = (k == "" ? "!" : k)
    else if (g_fn[name] != k) g_fn[name] = "!"
    if (pub && k != "") g_pub[name] = 1
  } else {
    if (!(name in local_fn)) local_fn[name] = (k == "" ? "!" : k)
    else if (local_fn[name] != k) local_fn[name] = "!"
  }
}
function feed_fn(chunk,    n, i, c, ret, idx) {
  n = length(chunk)
  for (i = 1; i <= n; i++) {
    c = substr(chunk, i, 1)
    if (!fn_seen_p) {
      if (c == "<") { fn_adepth++; continue }
      if (c == ">" && fn_adepth > 0) { fn_adepth--; continue }
      if (c == "(" && fn_adepth == 0) { fn_seen_p = 1; fn_pdepth = 1; continue }
      if (c == "{" || c == ";") { in_fn = 0; return }
      continue
    }
    if (fn_pdepth > 0) {
      if (c == "(") fn_pdepth++
      else if (c == ")") fn_pdepth--
      continue
    }
    if (c == "{" || c == ";") {
      sub(/(^|[^A-Za-z0-9_])where([^A-Za-z0-9_].*)?$/, "", fn_ret_buf)
      idx = index(fn_ret_buf, "->")
      ret = (idx > 0 ? substr(fn_ret_buf, idx + 2) : "")
      record_fn_ret(fn_name, ret, fn_pub)
      in_fn = 0; fn_ret_buf = ""
      return
    }
    fn_ret_buf = fn_ret_buf c
  }
  if (fn_seen_p && fn_pdepth == 0) fn_ret_buf = fn_ret_buf " "
  fn_lines++
  if (fn_lines > 25) { in_fn = 0; fn_ret_buf = "" }
}
# Classify an expression as "ed", "md", or "".
# for_ent=1 allows editor-entity names (`ed_*`), for_ent=0 uses strict receiver names.
# allow_self=1 allows bare `self` inside `impl Editor`.
function expr_kind(e, for_ent, allow_self,    k, op, head, mname, inner, id, bi) {
  for (k = 0; k < 10; k++) {
    e = trim(e)
    while (sub(/\?$/, "", e)) e = trim(e)
    e = strip_parens(e)
    while (sub(/^(&[[:space:]]*(mut[[:space:]]+)?|\*[[:space:]]*)/, "", e)) { e = trim(e); e = strip_parens(e) }
    if (substr(e, length(e), 1) == ")") {
      op = matching_open(e, length(e), "(", ")")
      if (op > 1) {
        head = trim(substr(e, 1, op - 1))
        sub(/::<[^>]*>$/, "", head); head = trim(head)
        if (head ~ /\.[A-Za-z_][A-Za-z0-9_]*$/) {
          mname = last_ident(head)
          if (mname ~ PASS_METHODS) {
            sub(/\.[A-Za-z_][A-Za-z0-9_]*$/, "", head)
            e = head
            continue
          }
        }
      }
    }
    break
  }
  if (e == "") return ""
  if (substr(e, length(e), 1) == ")") {
    op = matching_open(e, length(e), "(", ")")
    if (op <= 1) return ""
    head = trim(substr(e, 1, op - 1))
    inner = trim(substr(e, op + 1, length(e) - op - 1))
    sub(/::<[^>]*>$/, "", head); head = trim(head)
    if (head !~ /[A-Za-z_][A-Za-z0-9_]*$/) return ""
    mname = last_ident(head)
    if ((mname in fn_ret) && fn_ret[mname] != "!") return fn_ret[mname]
    if (mname == "modes") return "md"
    if (mname ~ /^(editor[0-9]*|[a-z0-9_]*_editor[0-9]*)$/) return "ed"
    if (mname == "Some" || mname == "Ok") return expr_kind(inner, for_ent, allow_self)
    if (mname == "clone" && head ~ /::clone$/) return expr_kind(inner, for_ent, allow_self)
    return ""
  }
  if (substr(e, length(e), 1) == "]") {
    bi = matching_open(e, length(e), "[", "]")
    if (bi > 1) e = trim(substr(e, 1, bi - 1))
  }
  if (e !~ /[A-Za-z_][A-Za-z0-9_]*$/) return ""
  id = last_ident(e)
  if (id == "self") return (allow_self && in_ed && e == "self") ? "ed" : ""
  if (is_md(id)) return "md"
  if (for_ent ? (is_ed(id) || is_ed_ent(id)) : is_ed(id)) return "ed"
  return ""
}
# Extract the receiver expression immediately preceding a `.` at dot_pos in s.
function extract_recv(s, dot_pos,    i, p, b, c) {
  p = 0; b = 0
  for (i = dot_pos - 1; i >= 1; i--) {
    c = substr(s, i, 1)
    if (c == ")") p++
    else if (c == "(") { if (p == 0) break; p-- }
    else if (c == "]") b++
    else if (c == "[") { if (b == 0) break; b-- }
    else if (p == 0 && b == 0) {
      if (c == ":") {
        if ((i > 1 && substr(s, i - 1, 1) == ":") || (i < dot_pos - 1 && substr(s, i + 1, 1) == ":")) continue
        break
      }
      if (c !~ /[A-Za-z0-9_.*?]/) break
    }
  }
  return trim(substr(s, i + 1, dot_pos - i - 1))
}
# Extract bound variable name (pat_var) and optional pattern-implied kind (pat_kind)
# from a simple `let` / `if let` pattern.
function parse_let_pat(pat,    i, n, p, c) {
  pat_var = ""; pat_kind = ""
  pat = trim(pat)
  # Strip type annotation after top-level single `:` (keeping `::`).
  n = length(pat); p = 0
  for (i = 1; i <= n; i++) {
    c = substr(pat, i, 1)
    if (c == "(" || c == "[" || c == "<") p++
    else if (c == ")" || c == "]" || c == ">") { if (p > 0) p-- }
    else if (c == ":" && p == 0) {
      if (substr(pat, i, 2) == "::") { i++; continue }
      pat = trim(substr(pat, 1, i - 1)); break
    }
  }
  while (1) {
    pat = trim(pat)
    if (sub(/^&[[:space:]]*(mut[[:space:]]+)?/, "", pat)) continue
    if (sub(/^ref[[:space:]]+/, "", pat)) continue
    if (sub(/^mut[[:space:]]+/, "", pat)) continue
    if (pat ~ /^([A-Za-z_][A-Za-z0-9_]*::)*(Some|Ok)\(.*\)$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*(Some|Ok)\(/, "", pat)
      sub(/\)$/, "", pat)
      continue
    }
    if (pat ~ /^([A-Za-z_][A-Za-z0-9_]*::)*Editor\(.*\)$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*Editor\(/, "", pat)
      sub(/\)$/, "", pat)
      pat_kind = "ed"
      continue
    }
    if (pat ~ /^([A-Za-z_][A-Za-z0-9_]*::)*ModeState\(.*\)$/) {
      sub(/^([A-Za-z_][A-Za-z0-9_]*::)*ModeState\(/, "", pat)
      sub(/\)$/, "", pat)
      pat_kind = "md"
      continue
    }
    break
  }
  pat = trim(pat)
  if (pat ~ /^[A-Za-z_][A-Za-z0-9_]*$/ && pat != "_") pat_var = pat
}
# Scan rhs fragment from pos 1 updating pend_pd/pend_bd; returns terminator pos
# (or 0 if none on this line) and sets rhs_term_len.
function find_rhs_end(str, pd, bd2,    n, i, c, c2, prev, rest) {
  n = length(str); rhs_term_len = 0; rhs_pd = pd; rhs_bd = bd2
  for (i = 1; i <= n; i++) {
    c = substr(str, i, 1); c2 = substr(str, i, 2)
    if (c == "(") rhs_pd++
    else if (c == ")") { if (rhs_pd > 0) rhs_pd-- }
    else if (c == "[") rhs_bd++
    else if (c == "]") { if (rhs_bd > 0) rhs_bd-- }
    else if (rhs_pd == 0 && rhs_bd == 0) {
      if (c == ";" || c == "{") { rhs_term_len = 1; return i }
      if (c2 == "&&" || c2 == "||") { rhs_term_len = 2; return i }
      if (substr(str, i, 4) == "else") {
        prev = (i > 1) ? substr(str, i - 1, 1) : ""
        rest = substr(str, i + 4, 1)
        if (prev !~ /[A-Za-z0-9_]/ && rest !~ /[A-Za-z0-9_]/) { rhs_term_len = 4; return i }
      }
    }
  }
  return 0
}
function finish_let(var, pkind, lscope, rhs, d, tail_after,    k) {
  if (var == "") return
  k = (pkind != "" ? pkind : expr_kind(rhs, 1, 1))
  if (k != "") {
    bind_at(var, k, lscope, d)
    if (lscope == "p" && index(tail_after, "{") && index(tail_after, "}")) bo[var] = 1
  } else if (lscope == "l" && (var in bk) && !(var in typed_line)) {
    delete bk[var]
  }
}
BEGIN {
  OWNED = "(=([^=>]|$)|\\+=|-=)"
  MD_FIELDS = "(last_pane|source_pending|edits_pending_since|last_synced_doc_rev)"
  MD_OP = "[[:space:]]*(=([^=>]|$)|\\|=|&=)"
  PASS_METHODS = "^(clone|cloned|copied|as_ref|as_mut|as_deref|as_deref_mut|unwrap|unwrap_or|unwrap_or_else|expect|upgrade|borrow|borrow_mut|deref|deref_mut|ok|ok_or|ok_or_else|map_err|inspect|inspect_err)$"
  n = split("new default clone cloned copied read write entity update get get_mut from into try_from try_into borrow borrow_mut as_ref as_mut deref deref_mut open state build create load take unwrap", gm, " ")
  for (k = 1; k <= n; k++) generic_fn[gm[k]] = 1
  n = split("List Quote Details Columns MathDisplay", bn, " ")
  for (k = 1; k <= n; k++) BLOCK_KINDS[bn[k]] = 1
  n = split(galias, ga, " "); for (k = 1; k <= n; k++) if (ga[k] != "") alias[ga[k]] = 1
  n = split(gfnret, gf, " ")
  for (k = 1; k <= n; k++) {
    if (gf[k] == "") continue
    eq = index(gf[k], "=")
    if (eq > 1) g_fnret[substr(gf[k], 1, eq - 1)] = substr(gf[k], eq + 1)
  }
}
FNR == 1 {
  pass++; s_blk = 0; s_str = 0; s_raw = 0; in_use = 0; use_buf = ""; in_fn = 0; fn_ret_buf = ""
  depth = 0; in_ed = 0; pend = 0; pend_let_var = ""; draw_on = 0; asks = 0
  scope_top = 0; scopes = 0; open_scope[0] = 0
  if (draws && pass == 2) read_block_names()
  for (x in bk) delete bk[x]
  for (x in cw_sh) delete cw_sh[x]
  if (mode == "scan") { for (x in alias) delete alias[x] }
  if (mode != "scan" && pass == 2) {
    aliasre = ""; for (x in alias) aliasre = aliasre (aliasre == "" ? "" : "|") x
    cw_re = (aliasre != "" ? names "|" aliasre : names)
    for (x in fn_ret) delete fn_ret[x]
    for (x in g_fnret) fn_ret[x] = g_fnret[x]
    for (x in local_fn) fn_ret[x] = local_fn[x]
  }
}
{
  s = code_of($0)
  if (!in_use && s ~ /^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]/) {
    in_use = 1; use_pub = (s ~ /^[[:space:]]*pub/); use_buf = ""
  }
  u = in_use
  if (in_use) {
    use_buf = (use_buf == "" ? s : use_buf " " s)
    if (index(s, ";")) {
      if (mode == "scan" || pass == 1) collect_aliases(use_buf, use_pub)
      if (draws && pass == 1) keep_names(use_buf)
      use_buf = ""; in_use = 0
    }
  }
  if (draws && !u) {
    if (pass == 1 && s ~ /^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?type[[:space:]]/) keep_names(s)
    walk_scopes(s)
  }
}
mode == "scan" || pass == 1 {
  if (!u) {
    if (in_fn) {
      feed_fn(s)
    } else if (s ~ /^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(const[[:space:]]+|async[[:space:]]+|unsafe[[:space:]]+|extern[[:space:]]+"[^"]*"[[:space:]]+)*fn[[:space:]]+[A-Za-z_][A-Za-z0-9_]*/) {
      fn_pub = (s ~ /^[[:space:]]*pub/)
      rest = s; sub(/^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?(const[[:space:]]+|async[[:space:]]+|unsafe[[:space:]]+|extern[[:space:]]+"[^"]*"[[:space:]]+)*fn[[:space:]]+/, "", rest)
      fn_name = first_ident(rest)
      sub(/^[A-Za-z_][A-Za-z0-9_]*/, "", rest)
      in_fn = 1; fn_seen_p = 0; fn_pdepth = 0; fn_adepth = 0; fn_ret_buf = ""; fn_lines = 0
      feed_fn(rest)
    }
  }
  next
}
draws && !u {
  # A function outside the owner that builds elements and tells two or more kinds
  # of block with content apart draws note blocks a second time; so does one that
  # shares out columns, and any use of the inks that only those blocks have.
  # `matches!` only asks about an element that is drawn already: what stands in
  # its brackets is not counted, the rest of the line is.
  if (!draw_on && s ~ /(^|[^A-Za-z0-9_])fn[[:space:]]+[A-Za-z_]/) {
    draw_on = 1; draw_open = 0; draw_depth = 0; draw_ui = 0; draw_cols = 0; draw_first = $0
    for (x in draw_kind) delete draw_kind[x]
  }
  if (draw_on) {
    if (s ~ /(^|[^A-Za-z0-9_])div\(\)|AnyElement|IntoElement|into_any_element/) draw_ui = 1
    if (s ~ /columns::widths\(/) draw_cols = 1
    asked = without_matches(s); t = asked
    while (match(t, "(^|[^A-Za-z0-9_])(" block_ty ")::[A-Za-z_][A-Za-z0-9_]*")) {
      m = last_ident(substr(t, RSTART, RLENGTH)); t = substr(t, RSTART + RLENGTH)
      if (m in BLOCK_KINDS) draw_kind[m] = 1
    }
    for (x in block_kind) if (asked ~ ("(^|[^A-Za-z0-9_:.])" x "([^A-Za-z0-9_]|$)")) draw_kind[block_kind[x]] = 1
    if (index(s, "{")) draw_open = 1
    draw_depth += braces(s)
    if (draw_open ? draw_depth <= 0 : s ~ /;[[:space:]]*$/) {
      n = 0; for (x in draw_kind) n++
      if (draw_ui && (n > 1 || draw_cols)) { br++; if (show) print "block-render:" file ": " draw_first > "/dev/stderr" }
      draw_on = 0
    }
  }
  if (s ~ /\.(bq_bg|task_box_bg|task_check_ink)([^A-Za-z0-9_]|$)/) { br++; if (show) print "block-render:" file ": " $0 > "/dev/stderr" }
}
{
  # Core writes: calls, path values (`ops::save_note`), and bare values (`.map(save_note)`).
  if (!skipcore && !u && s ~ cw_re) {
    hit = 0; pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), /[A-Za-z_][A-Za-z0-9_]*/)) {
      id_start = pos + RSTART - 1
      id_len = RLENGTH
      id = substr(s, id_start, id_len)
      pos = id_start + id_len
      if (id !~ ("^(" cw_re ")$")) continue
      prev_ch = (id_start > 1) ? substr(s, id_start - 1, 1) : ""
      before = substr(s, 1, id_start - 1); sub(/[[:space:]]+$/, "", before)
      after = substr(s, id_start + id_len); sub(/^[[:space:]]+/, "", after)
      if (prev_ch == ".") continue
      if (before ~ /(^|[^A-Za-z0-9_])(fn|struct|enum|trait|type|mod|const|static)$/) continue
      if (before ~ /(^|[^A-Za-z0-9_])let([[:space:]]+mut)?$/) continue
      if (after ~ /^:([^:]|$)/) continue
      if (after ~ /^::([^<]|$)/) continue
      if (after ~ /^=([^=>]|$)/) continue
      if (after ~ /^(\(|::<)/) { hit = 1; break }
      if (before ~ /::$/) { hit = 1; break }
      if (!(id in cw_sh) \
          && before ~ /(^|[(\[,{:|&]|(^|[^=!<>])=|=>|(^|[^A-Za-z0-9_])return)$/ \
          && after ~ /^([,)\]\};]|$|as[[:space:]]+(unsafe[[:space:]]+)?fn([^A-Za-z0-9_]|$))/) {
        hit = 1; break
      }
    }
    if (hit) { cw++; if (show) print "core-write:" file ": " $0 > "/dev/stderr" }
    # Track local variable/parameter shadowing of names matching cw_re.
    t = s
    while (match(t, /(^|[^A-Za-z0-9_])let[[:space:]]+(mut[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*/)) {
      m = substr(t, RSTART, RLENGTH); t = substr(t, RSTART + RLENGTH)
      v = last_ident(m)
      if (v ~ ("^(" cw_re ")$")) cw_sh[v] = depth
    }
    if (s ~ /(^|[^A-Za-z0-9_])fn[[:space:]]/) {
      t = s
      while (match(t, /[A-Za-z_][A-Za-z0-9_]*[[:space:]]*:([^:]|$)/)) {
        m = substr(t, RSTART, RLENGTH); t = substr(t, RSTART + RLENGTH)
        v = first_ident(m)
        if (v ~ ("^(" cw_re ")$")) cw_sh[v] = depth
      }
    }
  }
  if (!ed && !md) {
    depth += braces(s)
    for (x in cw_sh) if (depth < cw_sh[x]) delete cw_sh[x]
    next
  }

  if (s ~ /^impl/) in_ed = (s ~ /^impl(<[^>]*>)?[[:space:]]+([^{]*[[:space:]]for[[:space:]]+)?([A-Za-z_][A-Za-z0-9_]*::)*Editor([[:space:]]|\{|<|$)/)
  if (s ~ /^}/) in_ed = 0
  for (x in typed_line) delete typed_line[x]
  scope = (s ~ /(^|[^A-Za-z0-9_])let[[:space:]]/ && s !~ /(^|[^A-Za-z0-9_])(if|while)[[:space:]]+let[[:space:]]/) ? "l" : "p"

  # Typed bindings: x: &mut Editor, x: Option<Entity<Editor>>, m: &mut ModeState.
  if (index(s, "Editor") || index(s, "ModeState")) {
    pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), /[A-Za-z_][A-Za-z0-9_]*[[:space:]]*:([^:]|$)/)) {
      ms = pos + RSTART - 1
      v = first_ident(substr(s, ms, RLENGTH))
      colon = ms + index(substr(s, ms, RLENGTH), ":") - 1
      # Extract type text after `:` up to top-level `,`, `)`, `=`, `{`, `;`, `|`, `->`.
      ad = 0; pd = 0; j = colon + 1
      while (j <= n) {
        c = substr(s, j, 1)
        if (c == "<") ad++
        else if (c == ">") { if (ad > 0) ad--; else break }
        else if (c == "(") pd++
        else if (c == ")") { if (pd > 0) pd--; else break }
        else if (ad == 0 && pd == 0) {
          if (c == "," || c == "=" || c == "{" || c == ";" || c == "|") break
          if (substr(s, j, 2) == "->") break
        }
        j++
      }
      tk = counted_type(substr(s, colon + 1, j - colon - 1))
      if (tk != "") {
        bind(v, tk, scope, s, ms)
        typed_line[v] = 1
      }
      pos = colon + 1
    }
  }

  # Continue a multi-line `let` / `if let` RHS.
  if (pend_let_var != "") {
    seg = trim(s)
    tpos = find_rhs_end(seg, pend_let_pd, pend_let_bd)
    pend_let_pd = rhs_pd; pend_let_bd = rhs_bd
    if (tpos > 0) {
      part = trim(substr(seg, 1, tpos - 1))
      if (part != "") pend_let_rhs = pend_let_rhs (substr(part, 1, 1) == "." ? "" : " ") part
      finish_let(pend_let_var, pend_let_pkind, pend_let_scope, pend_let_rhs, pend_let_depth, substr(seg, tpos))
      pend_let_var = ""
    } else {
      if (seg != "") pend_let_rhs = pend_let_rhs (substr(seg, 1, 1) == "." ? "" : " ") seg
      pend_let_lines--
      if (pend_let_lines <= 0) pend_let_var = ""
    }
  }

  # `let`, `if let`, `while let`, `let ... else`, `&& let` bindings.
  if (index(s, "let")) {
    pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), /(^|[^A-Za-z0-9_])let[[:space:]]+/)) {
      ms = pos + RSTART - 1
      ml = RLENGTH
      let_pos = ms + index(substr(s, ms, ml), "let") - 1
      pre = trim(substr(s, 1, let_pos - 1))
      lscope = (pre ~ /(^|[^A-Za-z0-9_])(if|while)$/ || pre ~ /&&$/) ? "p" : "l"
      after_let = substr(s, ms + ml)
      # Find top-level `=` (not `==`, `!=`, `<=`, `>=`, `=>`).
      eq = 0; pd = 0; bd2 = 0; an = length(after_let)
      for (i = 1; i <= an; i++) {
        c = substr(after_let, i, 1)
        if (c == "(") pd++
        else if (c == ")") { if (pd > 0) pd-- }
        else if (c == "[") bd2++
        else if (c == "]") { if (bd2 > 0) bd2-- }
        else if (pd == 0 && bd2 == 0) {
          if (c == ";" || c == "{") break
          if (c == "=") {
            pc = (i > 1) ? substr(after_let, i - 1, 1) : ""
            nc = substr(after_let, i + 1, 1)
            if (pc !~ /[=!<>]/ && nc !~ /[=>]/) { eq = i; break }
          }
        }
      }
      if (eq == 0) { pos = ms + ml; continue }
      parse_let_pat(substr(after_let, 1, eq - 1))
      rhs_all = substr(after_let, eq + 1)
      tpos = find_rhs_end(rhs_all, 0, 0)
      if (tpos > 0) {
        rhs = trim(substr(rhs_all, 1, tpos - 1))
        d = depth + braces(substr(s, 1, let_pos))
        finish_let(pat_var, pat_kind, lscope, rhs, d, substr(rhs_all, tpos))
        pos = ms + ml + eq + tpos + rhs_term_len - 1
      } else {
        if (pat_var != "") {
          pend_let_var = pat_var; pend_let_pkind = pat_kind; pend_let_scope = lscope
          pend_let_depth = depth + braces(substr(s, 1, let_pos))
          pend_let_rhs = trim(rhs_all); pend_let_pd = rhs_pd; pend_let_bd = rhs_bd; pend_let_lines = 8
        }
        break
      }
    }
  }

  # Closure parameter of an editor entity update (on this line or the next ones).
  if (pend > 0) {
    if (match(s, /\|[[:space:]]*(mut[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*/)) { bind(last_ident(substr(s, RSTART, RLENGTH)), "ed", "p", s, RSTART); pend = 0 }
    else pend--
  }
  if (index(s, "update")) {
    pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), /(Entity(::)?<([A-Za-z_][A-Za-z0-9_]*::)*Editor>::update|update_entity[[:space:]]*\([[:space:]]*[^,)]+|\.update(_in)?[[:space:]]*\()/)) {
      ms = pos + RSTART - 1; ml = RLENGTH
      m = substr(s, ms, ml); rest = substr(s, ms + ml)
      pos = ms + ml
      if (m ~ /^Entity/) ok = 1
      else if (m ~ /^update_entity/) {
        arg = m; sub(/^update_entity[[:space:]]*\(/, "", arg)
        ok = (expr_kind(arg, 1, 0) == "ed")
      } else {
        recv = extract_recv(s, ms)
        ok = (expr_kind(recv, 1, 0) == "ed")
      }
      if (!ok) continue
      if (match(rest, /\|[[:space:]]*(mut[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*/)) bind(last_ident(substr(rest, RSTART, RLENGTH)), "ed", "p", s, ms + ml + RSTART - 1)
      else pend = 3
    }
  }

  # Writes.
  w = 0
  if (ed && (index(s, "dirty") || index(s, "doc_rev"))) {
    pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), ("\\.(dirty|doc_rev)[[:space:]]*" OWNED))) {
      dot = pos + RSTART - 1
      pos = dot + RLENGTH
      recv = extract_recv(s, dot)
      if (expr_kind(recv, 0, 1) == "ed") { w = 1; break }
    }
  }
  if (md && !w && s ~ MD_FIELDS) {
    pos = 1; n = length(s)
    while (pos <= n && match(substr(s, pos), ("\\." MD_FIELDS MD_OP))) {
      dot = pos + RSTART - 1
      pos = dot + RLENGTH
      recv = extract_recv(s, dot)
      if (expr_kind(recv, 0, 0) == "md") { w = 1; break }
    }
  }
  fw += w
  if (w && show) print "foreign-write:" file ": " $0 > "/dev/stderr"

  # Scopes.
  depth += braces(s)
  semi = index(s, ";")
  for (x in cw_sh) if (depth < cw_sh[x]) delete cw_sh[x]
  for (x in bk) {
    if (depth < bd[x]) { delete bk[x]; continue }
    if (bs[x] != "p") continue
    if (depth > bd[x]) bo[x] = 1
    else if (bo[x] || semi) delete bk[x]
  }
}
END {
  if (mode == "scan") {
    for (x in pub_seen) print "alias", x
    for (x in g_pub) if ((g_fn[x] == "ed" || g_fn[x] == "md") && !(x in generic_fn)) print "fnret", x "=" g_fn[x]
  } else {
    print cw + 0, fw + 0, br + 0
  }
}
'
printf '%s\n' "$ANALYZE_AWK" > "$awkf" || { say_fail "failed to write awk temp file"; exit 1; }
pub_aliases=""
pub_fn_rets=""
if [[ ! -d "$GATE" ]] || ! find "$GATE" -name '*.rs' -exec awk -v mode=scan -v names="$CORE_WRITE_NAMES" -v galias= -v gfnret= -f "$awkf" {} + > "$scan_out"; then
  say_fail "gate symbol scan failed"
else
  while read -r kind val; do
    case "$kind" in
      alias) pub_aliases="$pub_aliases $val" ;;
      fnret) pub_fn_rets="$pub_fn_rets $val" ;;
    esac
  done < "$scan_out"
  if ! find "$GATE" -name '*.rs' > "$gate_list"; then
    say_fail "gate file listing failed"
  else
    while IFS= read -r f; do
      if ! body "$f" > "$tb"; then
        say_fail "body scan failed on ${f#$ROOT/}"
        continue
      fi
      n=0
      grep_rc=0
      n=$(grep -cE "$WRITE_RE" "$tb") || grep_rc=$?
      if (( grep_rc > 1 )); then
        say_fail "disk-write scan failed on ${f#$ROOT/}"
        continue
      fi
      if (( 10#$n > 0 )); then
        echo "disk:${f#$ROOT/} $n" >> "$cur" || { say_fail "failed to record disk:${f#$ROOT/}"; continue; }
      fi
      skipcore=0 ed=1 md=1 draws=1
      [[ "$f" == "$CORE_WRITE_CHANNEL" ]] && skipcore=1
      # Exact owner paths from AGENTS.md#Mechanism Owners (`editor-state`, `mode-state`, `block-drawing`).
      [[ "$f" == "$GATE/editor.rs" || "$f" == "$GATE/editor_savebase.rs" ]] && ed=0
      [[ "$f" == "$GATE/modes.rs" ]] && md=0
      [[ "$f" == "$GATE/blockdraw.rs" ]] && draws=0
      if ! counts="$(awk -v names="$CORE_WRITE_NAMES" -v galias="$pub_aliases" -v gfnret="$pub_fn_rets" -v skipcore="$skipcore" -v ed="$ed" -v md="$md" -v draws="$draws" -v show="${ARCH_CHECK_SHOW:-0}" -v file="${f#$ROOT/}" -f "$awkf" "$tb" "$tb")"; then
        say_fail "analyze failed on ${f#$ROOT/}"
        continue
      fi
      read -r cw fw br <<< "$counts"
      if (( 10#$cw > 0 )); then
        echo "core-write:${f#$ROOT/} $cw" >> "$cur" || { say_fail "failed to record core-write:${f#$ROOT/}"; continue; }
      fi
      if (( 10#$fw > 0 )); then
        echo "foreign-write:${f#$ROOT/} $fw" >> "$cur" || { say_fail "failed to record foreign-write:${f#$ROOT/}"; continue; }
      fi
      if (( 10#$br > 0 )); then
        echo "block-render:${f#$ROOT/} $br" >> "$cur" || { say_fail "failed to record block-render:${f#$ROOT/}"; continue; }
      fi
    done < "$gate_list"
  fi
fi

sort -o "$cur" "$cur" || { say_fail "failed to sort scan output"; }

validate_baseline() {
  local base_file="$1"
  tr -d '\r' < "$base_file" | awk -v file="$base_file" '
    /^[[:space:]]*($|#)/ { next }
    NF != 2 || $2 !~ /^[0-9]+$/ {
      printf "ARCH FAIL: %s:%d: invalid baseline line (expected KEY COUNT)\n", file, FNR
      bad = 1
      next
    }
    ($1 in seen) {
      printf "ARCH FAIL: %s:%d: duplicate baseline key \x27%s\x27\n", file, FNR, $1
      bad = 1
      next
    }
    { seen[$1] = 1 }
    END { exit (bad ? 1 : 0) }
  '
}

baseline_lookup() {
  local base_file="$1" key="$2"
  tr -d '\r' < "$base_file" | awk -v k="$key" '
    /^[[:space:]]*($|#)/ { next }
    $1 == k {
      v = $2
      sub(/^0+/, "", v)
      if (v == "") v = "0"
      print v
      exit
    }
  '
}

if [[ -f "$BASE" ]]; then
  if ! validate_baseline "$BASE"; then
    fail=1
  fi
fi

if (( UPDATE )); then
  (( fail )) && { echo "arch-check: FAILED (refusing --update after scan error)"; exit 1; }
  # Lock in gains only: each entry becomes min(current, baseline); entries
  # without a baseline are written only on the first run.
  new="$(mktemp)"
  while read -r k v; do
    if [[ -f "$BASE" ]]; then
      b=$(baseline_lookup "$BASE" "$k")
      if [[ -z "$b" ]]; then echo "arch-check: $k has no baseline; not added (a new entry needs a maintainer's OK in ARCHITECTURE.md \"Exceptions\")"; continue; fi
      (( 10#$v < 10#$b )) || v=$b
    fi
    echo "$k $v" >> "$new" || { rm -f "$new"; say_fail "failed to write new baseline"; exit 1; }
  done < "$cur"
  { echo "# arch-check baseline: may only shrink (scripts/arch-check.sh --update locks in gains)"; cat "$new"; } > "$BASE" || { rm -f "$new"; say_fail "failed to update baseline"; exit 1; }
  rm -f "$new"
  echo "arch-check: baseline written"
  exit $fail
fi

[[ -f "$BASE" ]] || { echo "arch-check: no baseline; run with --update once"; exit 1; }

hint() {
  case "$1" in
    lines:*)      echo "Split the file by responsibility (ARCHITECTURE.md \"Budgets\"); a file over $LINE_LIMIT non-test lines may grow at most $LINE_SLACK lines in total above its baseline. Move code out (or delete checks the structure already guarantees) to make room." ;;
    impl-files:*) echo "Do not add another file of methods to this type. Put the behaviour in the sub-component that owns the state (ARCHITECTURE.md \"State owners\")." ;;
    pub-fields:*) echo "Do not add public fields to this type. Keep the state in the component that owns it and expose methods or events (ARCHITECTURE.md \"State owners\")." ;;
    disk:*)       echo "UI code does not write to disk directly. Go through the channel in ARCHITECTURE.md \"Side effects\" (core treeops / library::save_note / Settings::save / the cache module)." ;;
    core-write:*) echo "Core's note and tree writes run as a TreeOpJob in the one queue (treedialogs/queue.rs; ARCHITECTURE.md \"Rules (T75)\", Write path), not from other UI code." ;;
    foreign-write:*) echo "Do not write another owner's fields (ARCHITECTURE.md \"Rules (T75)\", Ownership): use Editor's set_dirty/mark_dirty/refresh_dirty/bump_rev*, or ModeState's set_last_pane/mark_source_pending/source_synced." ;;
    block-render:*) echo "Lists, quotes, folds, columns and formulas of a note are drawn only in crates/marklore-gate/src/blockdraw.rs (AGENTS.md \"Mechanism Owners\", block-drawing). Call render_block and implement BlockHost for what differs in this place; do not match the kinds of block again." ;;
  esac
}

shrunk=0
while read -r k v; do
  b=$(baseline_lookup "$BASE" "$k")
  if [[ -z "$b" ]]; then
    case "$k" in
      lines:*|disk:*|core-write:*|foreign-write:*|block-render:*) say_fail "$k is new ($v). $(hint "$k")" ;;
      *) say_fail "$k has no baseline. $(hint "$k")" ;;
    esac
  elif [[ "$k" == lines:* ]] && (( 10#$v > 10#$b && 10#$v <= 10#$b + LINE_SLACK )); then
    echo "arch-check: note: $k $b -> $v (within the $LINE_SLACK-line total slack; report it)"
  elif (( 10#$v > 10#$b )); then
    say_fail "$k grew $b -> $v. $(hint "$k")"
  elif (( 10#$v < 10#$b )); then
    shrunk=1
  fi
done < "$cur"
if (( ! fail )); then
  tr -d '\r' < "$BASE" | awk '!/^[[:space:]]*($|#)/ && NF==2 {print $1}' | while read -r k; do
    awk -v k="$k" '$1 == k { ok = 1; exit } END { exit !ok }' "$cur" || echo "arch-check: $k is gone from the code (baseline can shrink)"
  done
  (( shrunk )) && echo "arch-check: some budgets shrank; run scripts/arch-check.sh --update to lock in the gain"
fi

if (( fail )); then echo "arch-check: FAILED (see ARCHITECTURE.md)"; exit 1; fi
echo "arch-check: OK"
