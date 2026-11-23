#!/usr/bin/env bash
# Measure line coverage of the whole workspace with cargo-llvm-cov.
# Writes summary.json, summary.txt and summary.md to $COVERAGE_DIR
# (default: target/coverage) and prints the per-file and total summary.
set -euo pipefail
cd "$(dirname "$0")/.."

readonly LLVM_COV_VERSION=0.9.1
out=${COVERAGE_DIR:-target/coverage}

die() { echo "coverage.sh: $*" >&2; exit 1; }

command -v jq >/dev/null || die "jq is required to format the summary; install it with your package manager"

installed=$(cargo llvm-cov --version 2>/dev/null | awk '{print $2}') || true
[ -n "$installed" ] ||
    die "cargo-llvm-cov is not installed; run: cargo install cargo-llvm-cov --version $LLVM_COV_VERSION --locked"
[ "$installed" = "$LLVM_COV_VERSION" ] ||
    die "cargo-llvm-cov $installed is installed but $LLVM_COV_VERSION is required; run: cargo install cargo-llvm-cov --version $LLVM_COV_VERSION --locked --force"
rustup component list --installed 2>/dev/null | grep -q '^llvm-tools' ||
    die "the llvm-tools-preview component is missing; run: rustup component add llvm-tools-preview"

mkdir -p "$out"
cargo llvm-cov clean --workspace
cargo llvm-cov --locked --workspace --all-features --no-report
cargo llvm-cov report --workspace --json --summary-only --output-path "$out/summary.json"

root=$PWD/
jq -r --arg root "$root" '
    def row($name; $l): [$name, ($l.count|tostring), ($l.covered|tostring), ($l.percent*100|round/100|tostring + "%")];
    [ (.data[0].files | sort_by(.filename)[] | row(.filename | ltrimstr($root); .summary.lines)),
      row("TOTAL"; .data[0].totals.lines) ]
    | (["File", "Lines", "Covered", "Line coverage"], .[]) | @tsv' \
    "$out/summary.json" | column -t -s $'\t' > "$out/summary.txt"

jq -r --arg root "$root" '
    def row($name; $l): "| \($name) | \($l.count) | \($l.covered) | \($l.percent*100|round/100)% |";
    "## Line coverage\n",
    "| File | Lines | Covered | Line coverage |",
    "| --- | ---: | ---: | ---: |",
    (.data[0].files | sort_by(.filename)[] | row("`" + (.filename | ltrimstr($root)) + "`"; .summary.lines)),
    row("**Total**"; .data[0].totals.lines)' \
    "$out/summary.json" > "$out/summary.md"

cat "$out/summary.txt"
