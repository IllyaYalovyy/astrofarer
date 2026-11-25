# Development

`scripts/check.sh` is shared by local checks, CI, and ktask. With no argument it
runs every stage; `fmt`, `clippy` and `test` run one stage, which is how CI
runs them. It checks formatting,
Clippy, property tests, 5,000 Shuttle schedules, the application's three feature
configurations, the tests of the thumbnailer and applet crates, and all workspace
targets. Core Clippy warnings fail the check;
workspace-wide lock/RefCell guards held across await also fail it. Other existing
application warnings remain visible.

## Headless UI tests

`iced_test`'s `Simulator` works with the tab view, so UI behaviour can be tested
without a display server. It is a dev-dependency taken from the same libcosmic
git source as `iced` (no `rev`, so Cargo.lock keeps pinning one commit, currently
`be7937d`); a `rev` would create a second copy of iced with incompatible types.
`tab::tests::simulator_click_on_item_text_emits_click_message` builds `Tab::view`
for a temporary directory, finds an item by its text, clicks it, and asserts that
the emitted message is `Message::Click(Some(index))` for that item. It runs in
`scripts/check.sh` with no `DISPLAY` or `WAYLAND_DISPLAY`, in all three feature
configurations.

- `cosmic::Theme` and `cosmic::Renderer` satisfy the `Simulator` bounds.
- Displayed names contain a zero-width space after dots (`bravo.\u{200b}txt`);
  select on that text.
- The renderer tries wgpu and falls back to tiny-skia. Tests should assert on
  messages and widget text. Snapshot assertions are not used because the
  rendered pixels depend on the backend chosen at run time.

Frames of the operations panel row and footer body, rendered from real throttled
operations on small disposable files (under 512 MiB in all), come from
`PROGRESS_EVIDENCE=1 KTASK_ARTIFACT_DIR=<dir> ICED_TEST_BACKEND=tiny-skia cargo test --package cosmic-files --lib progress_evidence -- --test-threads=1`.
`build.rs` only builds these cases when `PROGRESS_EVIDENCE` is set; a normal test run keeps
just their storage-budget test. The frames are headless renders of the view functions, not
captures of a window.

## Folder size benchmark

Folder sizes are counted by `dir_size::calculate_dir_size` with the `ignore`
crate's parallel walker (no filters, symlinks not followed) on a blocking
thread, never on the async executor; the async side only forwards snapshots at
the existing 100 ms rate limit. A walk uses at most 8 threads, and a
process-wide semaphore lets at most 2 folders walk at once (the rest wait), so
the whole process uses at most 16 walker threads. `dir_size::tests::bench_17k_files`
builds 17,280 files in 258 nested folders (every test tree stays under 20,000
entries), then times the previous
single-threaded `WalkDir` walk (kept in the test module) against the new one
on a warm cache, five alternating runs each, and asserts equal totals and a
faster median. It runs as part of `scripts/check.sh`; to see the timings:

```
cargo test --package cosmic-files --lib dir_size::tests::bench -- --nocapture
```

`DIR_SIZE_BENCH_DIR` chooses where the fixture is built (default: the system
temporary directory). Measured on the development machine: legacy median
404 ms, new median 65 ms.

## Coverage

`scripts/coverage.sh` measures line coverage of the whole workspace (all
features, all tests) with cargo-llvm-cov 0.9.1 and the `llvm-tools-preview`
component. It prints a per-file and total summary and writes `summary.txt`,
`summary.md` and `summary.json` to `target/coverage`. It fails with install
instructions if the tool is missing or has a different version. The `Coverage`
job in `.github/workflows/quality.yml` runs it on pull requests and publishes the
table in the job summary; it is separate from `scripts/check.sh`.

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
task-specific; see CONTRIBUTING.md and TESTING.md.

## Branch protection and review

`.github/workflows/quality.yml` runs on pull requests to `main` and on pushes to
`main`, with one job per stage of `scripts/check.sh` plus coverage. Together
`Format`, `Clippy` and `Test` cover everything `scripts/check.sh` runs.
Repository settings are not managed by the repository; the owner configures
them. In Settings > Branches, protect `main` with:

- Require a pull request before merging, with these status checks required
  (exact job names): `Format`, `Clippy`, `Test`, `Coverage`. Optionally also
  require the Core safety jobs: `miri`, `address sanitizer`, `thread sanitizer`,
  `Fuzz controller`, `Fuzz channel`.
- Require branches to be up to date before merging.
- Required approving reviews: 1.
- Require review from Code Owners. `.github/CODEOWNERS` names `@IllyaYalovyy` as
  owner of every path.
- Dismiss stale pull request approvals when new commits are pushed.
- Apply to administrators, and block force pushes and deletions.

An approval from the owner, a human, is required for every merge; AI review
never substitutes for it.

## ktask

From this checkout, with ktask and jq installed:

```sh
./scripts/configure-ktask.sh
ktask --json checks
ktask --json profile effective
ktask --json list
```

Setup inherits your model defaults, enables baseline checks, and uses local-only
delivery for the first local pass. To deliver through pull requests once branch
protection is in place, run `ktask --json delivery --mode pr --remote origin
--base main --if-version <current version from ktask --json delivery>`. ktask
then opens a pull request instead of committing locally, and the owner's
approval still gates the merge. It does not start a runner or change global defaults. New code tasks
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
