#!/usr/bin/env bash
# Every check a branch passes before it is merged:
#   tests of every workspace crate, the gate's shot tests, the Windows build with the disk-write lint and as released,
#   the architecture checks (and their self-test), the design lint, and the shrink-only baselines.
# Usage: bash scripts/check.sh [--only build|check|quick|scripts|unix] [BASE]
#   --only build: only the checks that compile (test, shot, windows, windows-release, windows-mcp);
#   --only quick: like build, but the gate is compiled for tests once (with shot) and only type-checked
#     without it; for fix rounds on a temporary branch, never instead of a full run before a merge;
#   --only check: every compile error of every crate at once, tests included, and nothing run; for code
#     written where it cannot be compiled, before a quick or full run;
#   --only scripts: only the script checks (arch, arch-selftest, dup-hint-selftest, test-nonzero-selftest, design, baselines), which need no Rust;
#   --only unix: the crates without a window ($unix_crates) tested on this Linux and type-checked for macOS, since
#     the checks on Windows never compile what is written for other systems.
#   BASE (default origin/main): the baselines may not grow relative to the merge base with BASE.
# Prints "== step" per check, the failing lines of each failed step, and "RESULT fail=N".
# Exits 0 only when every check passed. Runs on Linux (Windows build via cargo xwin) and on Windows.
set -u
cd "$(dirname "${BASH_SOURCE[0]}")/.."

only=all
if [ "${1:-}" = --only ]; then
    case "${2:-}" in
        build | check | quick | scripts | unix) only=$2 ;;
        *) echo "usage: bash scripts/check.sh [--only build|check|quick|scripts|unix] [BASE]" >&2; exit 2 ;;
    esac
    shift 2
fi
base_ref=${1:-origin/main}
fail=0
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT

step() {
    local name=$1
    shift
    echo "== $name"
    if ! "$@" > "$logs/$name.log" 2>&1; then
        fail=$((fail + 1))
        # A panic's message is on the lines after it, a compiler error's place on the next line.
        # The panic names the test, so the runner's own "... FAILED" lines would only use up the space.
        # A test that returns an error has no panic: its name is on the line above its output.
        # A test program that dies (its stack used up) has neither: the system's words name the test.
        awk '/^test .* FAILED$|--- FAILED$/ { next } /^---- .* stdout ----/ { name = $0; next } /^Error: / { print name; print; next } /^error\[/ { print; n = 1; next } /^error|^ERROR|FAILED|^FAIL|^assertion|^ +(left|right):|overflowed its stack|has been running for over|process didn.t exit successfully/ { print; next } /panicked/ { print; n = 2; next } n > 0 { print; n-- }' "$logs/$name.log" | head -30
        grep -qE "^error|^ERROR|FAILED|panicked|^FAIL" "$logs/$name.log" || tail -5 "$logs/$name.log"
    fi
}

case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*) win_cargo=(cargo) ;;
    *) win_cargo=(cargo xwin) ;;
esac

# A baseline line is "<key> <count>". A key that is new, or a count that grew, since the merge base fails,
# and so does a file that is new or gone.
baselines_shrink_only() {
    local mb f old_bl="$logs/old.bl" cur_bl="$logs/cur.bl"
    mb=$(git merge-base HEAD "$base_ref") || { echo "ERROR baselines: no merge base with $base_ref"; return 1; }
    local bad=0 known
    known=$(git ls-tree --name-only "$mb" scripts/ | grep -- '-baseline\.txt$') \
        || { echo "ERROR baselines: found no baseline in $base_ref"; return 1; }
    for f in scripts/*-baseline.txt; do
        grep -qxF -- "$f" <<< "$known" || { echo "ERROR baselines: $f is new since $base_ref"; bad=1; }
    done
    for f in $known; do
        [ -f "$f" ] || { echo "ERROR baselines: $f is gone"; bad=1; continue; }
        # Not in one pipe: that would hide a failing git show.
        git show "$mb:$f" > "$logs/old.raw" || { echo "ERROR baselines: failed to read $mb:$f"; bad=1; continue; }
        tr -d '\r' < "$logs/old.raw" > "$old_bl"
        tr -d '\r' < "$f" > "$cur_bl" || { echo "ERROR baselines: failed to read $f"; bad=1; continue; }
        if ! awk -v file="$f" '
            /^[[:space:]]*(#|$)/ { next }
            NF != 2 || $2 !~ /^[0-9]+$/ {
                printf "ERROR baselines: %s:%d: invalid baseline line (expected KEY COUNT)\n", file, FNR
                bad = 1
                next
            }
            FILENAME == ARGV[1] {
                if ($1 in old) {
                    printf "ERROR baselines: %s:%d: duplicate key '\''%s'\'' in base\n", file, FNR, $1
                    bad = 1
                    next
                }
                old[$1] = $2 + 0
                next
            }
            ($1 in seen) {
                printf "ERROR baselines: %s:%d: duplicate key '\''%s'\''\n", file, FNR, $1
                bad = 1
                next
            }
            { seen[$1] = 1 }
            !($1 in old) { print "ERROR baselines: " file ": new entry " $1 " " $2; bad = 1; next }
            $2 + 0 > old[$1] + 0 { print "ERROR baselines: " file ": " $1 " grew from " old[$1] " to " $2; bad = 1 }
            END { exit bad }
        ' "$old_bl" "$cur_bl"; then
            bad=1
        fi
    done
    return $bad
}

unix_crates=(-p marklore-core -p marklore-index -p marklore-ai)
if [ "$only" = unix ]; then
    step test-linux bash scripts/cargo-test-nonzero.sh -- cargo test -q --locked --no-fail-fast "${unix_crates[@]}"
    step check-macos cargo check -q --locked --tests --target aarch64-apple-darwin "${unix_crates[@]}"
    echo "RESULT fail=$fail"
    [ "$fail" -eq 0 ]
    exit
fi

if [ "$only" = check ]; then
    cargo check --locked --keep-going --workspace --lib --bins --tests --examples || fail=$((fail + 1))
    cargo check --locked --keep-going -p marklore-gate --bins --tests --features shot || fail=$((fail + 1))
    "${win_cargo[@]}" check --locked --profile gate --target x86_64-pc-windows-msvc -p marklore-gate || fail=$((fail + 1))
    echo "RESULT fail=$fail"
    [ "$fail" -eq 0 ]
    exit
fi

if [ "$only" = quick ]; then
    step test bash scripts/cargo-test-nonzero.sh -- cargo test -q --locked --no-fail-fast --workspace --exclude marklore-gate
    step gate-check cargo check -q --locked -p marklore-gate --bins --tests
elif [ "$only" != scripts ]; then
    step test bash scripts/cargo-test-nonzero.sh -- cargo test -q --locked --no-fail-fast --workspace
fi
if [ "$only" != scripts ]; then
    step shot bash scripts/cargo-test-nonzero.sh -- cargo test -q --locked --no-fail-fast -p marklore-gate --bin marklore-gate --features shot
    step windows "${win_cargo[@]}" clippy -q --locked --profile gate --target x86_64-pc-windows-msvc --features shot \
        -p marklore-gate -- -A clippy::all -D clippy::disallowed_methods -D clippy::await_holding_lock
    # The program people get: without `shot`, what only the scripts call must be gone.
    step windows-release "${win_cargo[@]}" check -q --locked --profile gate --target x86_64-pc-windows-msvc -p marklore-gate
    step windows-mcp "${win_cargo[@]}" build -q --locked --profile gate --target x86_64-pc-windows-msvc \
        -p marklore-ai --bin marklore-mcp
fi
if [ "$only" != build ] && [ "$only" != quick ]; then
    step arch bash scripts/arch-check.sh
    step arch-selftest bash scripts/arch-check-selftest.sh
    step dup-hint-selftest bash scripts/dup-hint-selftest.sh
    step test-nonzero-selftest bash scripts/cargo-test-nonzero-selftest.sh
    step design bash scripts/design-lint.sh
    step baselines baselines_shrink_only
fi

echo "RESULT fail=$fail"
[ "$fail" -eq 0 ]
