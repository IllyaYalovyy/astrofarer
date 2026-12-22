#!/usr/bin/env bash
# Local entry point for all checks. With no argument it runs every stage.
# CI runs one stage per job (Format, Clippy, Test) so each can be a required
# status check: scripts/check.sh fmt|clippy|test.
set -euo pipefail
cd "$(dirname "$0")/.."
# Every stage builds another variant, so incremental caches are rarely reused,
# and Cargo never removes them: they would fill the disk.
export CARGO_INCREMENTAL=0
# A GPU device for every headless render made the UI tests take minutes.
export ICED_TEST_BACKEND=tiny-skia

# Each version bump renames the workspace's own artifacts, and Cargo never removes the old ones.
remove_stale_artifacts() {
    [[ -d target ]] || return 0
    find target -type d \( -path '*/build/astrofarer*/*' -o -path '*/incremental/*' \) \
        -prune -mmin +360 -exec rm -rf {} +
}

stage_fmt() {
    cargo fmt --all -- --check
    cargo fmt --manifest-path fuzz/Cargo.toml -- --check
}

stage_clippy() {
    cargo clippy --locked --package astrofarer-core --all-targets -- -D warnings
    cargo clippy --locked --workspace --all-targets --all-features -- \
        -D clippy::await_holding_lock -D clippy::await_holding_refcell_ref
}

stage_test() {
    cargo test --locked --package astrofarer-core
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg shuttle" \
        CARGO_TARGET_DIR=target/shuttle cargo test --locked --package astrofarer-core --test concurrency
    cargo test --locked --package astrofarer --no-default-features
    cargo test --locked --package astrofarer
    cargo test --locked --package astrofarer-thumbnailer
    cargo test --locked --package astrofarer-applet
    cargo check --locked --workspace --all-targets --all-features
}

case "${1:-all}" in
    all)
        if [[ -n ${KTASK_BASE_COMMIT:-} ]]; then
            python3 scripts/check-version.py --worktree "$KTASK_BASE_COMMIT"
        fi
        remove_stale_artifacts
        stage_fmt
        stage_clippy
        stage_test
        ;;
    fmt) stage_fmt ;;
    clippy) stage_clippy ;;
    test) stage_test ;;
    *) echo "usage: $0 [fmt|clippy|test]" >&2; exit 2 ;;
esac
