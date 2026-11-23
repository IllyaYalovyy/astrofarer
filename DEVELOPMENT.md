# Development

`scripts/check.sh` is shared by local checks, CI, and ktask. It checks formatting,
Clippy, property tests, 5,000 Shuttle schedules, the application's three feature
configurations, the tests of the thumbnailer and applet crates, and all workspace
targets. Core Clippy warnings fail the check;
workspace-wide lock/RefCell guards held across await also fail it. Other existing
application warnings remain visible.

## Coverage

`scripts/coverage.sh` measures line coverage of the whole workspace (all
features, all tests) with cargo-llvm-cov 0.9.1 and the `llvm-tools-preview`
component. It prints a per-file and total summary and writes `summary.txt`,
`summary.md` and `summary.json` to `target/coverage`. It fails with install
instructions if the tool is missing or has a different version. The `Coverage`
CI workflow runs it on pull requests and publishes the table in the job summary;
it is separate from `scripts/check.sh`.

Baseline, measured on the tree at 535947f (Rust 1.95.0, cargo-llvm-cov 0.9.1,
cold run; all tests passed). "Lines" counts instrumented lines.

| File | Lines | Covered | Line coverage |
| --- | ---: | ---: | ---: |
| `src/app.rs` | 5135 | 142 | 2.77% |
| `src/tab.rs` | 4242 | 593 | 13.98% |
| `src/dialog.rs` | 1432 | 0 | 0% |
| `src/operation/recursive.rs` | 530 | 262 | 49.43% |
| `src/archive.rs` | 222 | 139 | 62.61% |
| **Workspace total** | 18943 | 2988 | 15.77% |

Later changes should compare against these numbers.

## Core safety

`astrofarer-core` contains the production operation controller and channel. Its
tests run without the GUI. `Core safety` CI runs Miri, AddressSanitizer,
ThreadSanitizer, and both cargo-fuzz targets on every PR. Fuzzing runs for 30
seconds per target, or 10 minutes in the weekly job. Failure artifacts preserve
crashing inputs; add minimized regressions to the checked-in corpus.

Analysis uses `nightly-2026-11-18` with `miri,rust-src` and cargo-fuzz `0.13.2`;
the application keeps its stable toolchain. Reproduce with:

```sh
cargo +nightly-2026-11-18 miri test --locked -p astrofarer-core
RUSTFLAGS=-Zsanitizer=thread CARGO_TARGET_DIR=target/tsan \
  cargo +nightly-2026-11-18 test --locked -Zbuild-std \
  --target x86_64-unknown-linux-gnu -p astrofarer-core --tests
cargo +nightly-2026-11-18 fetch --locked --manifest-path fuzz/Cargo.toml
CARGO_NET_OFFLINE=true cargo +nightly-2026-11-18 fuzz run controller -- \
  -max_total_time=30 -timeout=5 -max_len=256
```

Use `address` and a separate target directory for ASan, and `channel` for the
second fuzzer. cargo-fuzz lacks `--locked`; fetch with it first, run offline,
and verify the lockfiles remain unchanged, as CI does.

Shuttle instruments synchronization and Notify in these modules, not the
application runtime or progress float. It treats atomics as sequentially
consistent, so it cannot establish correctness under weaker memory orderings.
It checks bounded schedules, not every possible execution.
Miri and sanitizers cover executed core tests; fuzzers cover
controller transitions and channel FIFO/close behavior. None prove the GUI,
native libraries, or filesystem operations safe. Integration evidence remains
task-specific; see CONTRIBUTING.md and TESTING.md. GitHub required-check rules
must be configured separately to prevent merging a failed check.

## ktask

From this checkout, with ktask and jq installed:

```sh
./scripts/configure-ktask.sh
ktask --json checks
ktask --json profile effective
ktask --json list
```

Setup inherits your model defaults, enables baseline checks, and uses local-only
delivery. It does not start a runner or change global defaults. New code tasks
receive independent correctness/evidence and simplicity reviews. Task evidence
belongs in `KTASK_ARTIFACT_DIR`; do not put large logs in Git.

## Upstream

Keep `origin` pointing to this project and `upstream` to
`https://github.com/pop-os/cosmic-files.git`. Review changes before importing them;
do not rewrite published history. Record the original issue/PR and commit for
imported work. There is no automatic upstream merge or deployment.

Keep COSMIC's installation and configuration identifiers. Build a drop-in package
with `scripts/package-rpm.sh` or `scripts/package-deb.sh`; see packaging/README.md
for native/container builds, installation, and rollback.
Verify compatibility with existing settings before daily-use releases. Distinct
side-by-side installation is deferred. Portal and application-embedded chooser
builds remain separate integration work.
