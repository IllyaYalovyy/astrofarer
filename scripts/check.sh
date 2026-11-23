#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all -- --check
cargo fmt --manifest-path fuzz/Cargo.toml -- --check
cargo clippy --locked --package astrofarer-core --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --all-features -- \
    -D clippy::await_holding_lock -D clippy::await_holding_refcell_ref
cargo test --locked --package astrofarer-core
RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--cfg shuttle" \
    CARGO_TARGET_DIR=target/shuttle cargo test --locked --package astrofarer-core --test concurrency
cargo test --locked --package cosmic-files --no-default-features
cargo test --locked --package cosmic-files
cargo test --locked --package cosmic-files --all-features
cargo test --locked --package cosmic-files-thumbnailer
cargo test --locked --package cosmic-files-applet
cargo check --locked --workspace --all-targets --all-features
