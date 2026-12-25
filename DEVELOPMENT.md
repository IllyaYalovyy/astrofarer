# Development

`scripts/check.sh` is shared by local checks, CI, and ktask. With no argument it
runs every stage and checks the version against the base revision when ktask
supplies one. CI runs `fmt`, `clippy`, and `test` separately. The script checks formatting,
Clippy, property tests, 5,000 Shuttle schedules, the application's tests with and
without default features, the tests of the thumbnailer and applet crates, and all
workspace targets with all features (which add only `jemalloc` and `desktop-applet`,
so they are compiled but their tests are not run a third time). Every compiler and Clippy warning
fails the check, with all features and without the default ones. A build without
some default features may leave what only they use unused. It builds with `CARGO_INCREMENTAL=0`, so
its many variants do not pile up incremental caches in `target`; `cargo build`
and `cargo test` run outside the script stay incremental. A run of every stage
first removes the workspace's own build artifacts and incremental caches that are
older than six hours, because each version bump gives them a new name.

## Headless UI tests

`iced_test`'s `Simulator` works with the tab view, so UI behaviour can be tested
without a display server. It is a dev-dependency taken from the same libcosmic
git source as `iced` (no `rev`, so Cargo.lock keeps pinning one commit, currently
`be7937d`); a `rev` would create a second copy of iced with incompatible types.
`tab::tests::simulator_click_on_item_text_emits_click_message` builds `Tab::view`
for a temporary directory, finds an item by its text, clicks it, and asserts that
the emitted message is `Message::Click(Some(index))` for that item. It runs in
`scripts/check.sh` with no `DISPLAY` or `WAYLAND_DISPLAY`, with and without
default features.

- `cosmic::Theme` and `cosmic::Renderer` satisfy the `Simulator` bounds.
- Displayed names contain a zero-width space after dots (`bravo.\u{200b}txt`);
  select on that text.
- `scripts/check.sh` selects the software renderer (`ICED_TEST_BACKEND=tiny-skia`).
  Without that variable the renderer tries wgpu first and creates a GPU device
  for every render, which made the UI tests take minutes. Tests should assert on
  messages and widget text. Snapshot assertions are not used because the
  rendered pixels depend on the backend chosen at run time.

Frames of the operations panel row and footer body, rendered from real throttled
operations on small disposable files (under 512 MiB in all), come from
`PROGRESS_EVIDENCE=1 KTASK_ARTIFACT_DIR=<dir> ICED_TEST_BACKEND=tiny-skia cargo test --package astrofarer --lib progress_evidence -- --test-threads=1`.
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
faster median. It is `#[ignore]`d, because a wall-clock verdict depends on the
load of the machine; run it and see the timings with:

```
cargo test --package astrofarer --lib dir_size::tests::bench -- --ignored --nocapture
```

`DIR_SIZE_BENCH_DIR` chooses where the fixture is built (default: the system
temporary directory). Measured on the development machine: legacy median
404 ms, new median 65 ms.

## Search

A search never touches the disk or a server on the GUI thread. `scan::TreeIndex`
lists the names below the folder in the background, once for all terms typed there;
`scan::scan_search` looks at them as they arrive; `scan::SearchFeed` turns the newest
hits into list items and hands them to the tab in batches. A finished index answers
further terms for a minute, and earlier ones are kept as a first guess for the next
search. On gvfs mounts folders are listed through
GIO, which describes all entries in one answer.

Indexes are only kept in memory. `scan::index_memory` counts the bytes of all of them
and lets them grow to the setting `search_memory_mb` together: indexes of earlier
searches go first, then listing stops and each search lists the remaining folders
itself, a part of at most 4,096 names per thread at a time.

`app::search_activity_tests::probe_typing_a_search` types a word into the application
in a folder of your choice and prints how long the GUI thread was busy, without drawing
(`SEARCH_PROBE_MEMORY_MB` sets the memory limit):

```
SEARCH_PROBE_DIR=<folder> SEARCH_PROBE_WORD=report cargo test --package astrofarer --lib probe_typing_a_search -- --ignored --nocapture
```

Measured on the development machine with 630 entries on a WebDAV drive answering
each request after 30 ms: the longest stall fell from 53.9 s to 1.2 ms, the time from
the last letter to all results from 54.9 s to 0.5 s, and the requests from 877 to 43.
In a local folder of 141,506 entries the GUI thread was busy for 11 ms instead of 2.3 s.
The earlier figures come from the same steps applied to the tab alone.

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

## Direct delivery

`.github/workflows/quality.yml` runs on pull requests to `main` and on pushes to
`main`, with one job per stage of `scripts/check.sh` plus version and coverage
checks.
The GitHub ruleset for `main` restricts branch updates to `@IllyaYalovyy`, who
pushes directly.

## Releases

`packages.yml` builds the RPM and the DEB for every push to `main`; `just rpm` and
`just deb` build them here. COPR builds the source RPM instead, with network access to
download the crates.

To publish a release:

1. `just release 1.19.0` sets the version, dates the changelog and commits that.
2. Review the commit.
3. `just publish` asks for confirmation, then pushes `main` and the tag `v1.19.0`.

`release.yml` then checks that the tag matches the version, is on `main` and has a
changelog section, and repeats Quality, Core safety and Packages. Only if all pass does it
publish the RPM, the DEB, the sources and `SHA256SUMS` on GitHub, with the changelog
section as notes. After that it builds the source RPM in COPR. If only COPR fails, rerun
the failed job; the GitHub release stays.

### COPR setup

Without `COPR_PROJECT` releases skip COPR. To set it up once, with a [Fedora account](https://accounts.fedoraproject.org/):

1. Copy the token from <https://copr.fedorainfracloud.org/api/> to `~/.config/copr`.
2. Create the project:

   ```sh
   copr-cli create astrofarer --chroot fedora-44-x86_64 --chroot fedora-45-x86_64 \
     --description "File manager for the COSMIC desktop"
   ```

3. Give the workflow the token and the project name:

   ```sh
   gh api -X PUT repos/IllyaYalovyy/astrofarer/environments/copr
   gh secret set COPR_CONFIG --env copr < ~/.config/copr
   gh variable set COPR_PROJECT --body <fedora-user>/astrofarer
   ```

The token expires after 180 days. Renew it on the same page and set the secret again.

## ktask

From this checkout, with ktask and jq installed:

```sh
./scripts/configure-ktask.sh
ktask --json checks
ktask --json profile effective
ktask --json list
```

Setup inherits your model defaults, enables baseline checks, and configures
direct delivery to `origin/main`. It does not start a runner or change global
defaults. New code tasks receive independent correctness/evidence and simplicity
reviews. Keep task evidence in `KTASK_ARTIFACT_DIR`.

## Upstream

Keep `origin` pointing to this project and `upstream` to
`https://github.com/pop-os/cosmic-files.git`. Review changes before importing them;
do not rewrite published history. Record the original issue/PR and commit for
imported work. There is no automatic upstream merge or deployment.

Build Astrofarer with `scripts/package-rpm.sh` or `scripts/package-deb.sh`.
See [the packaging guide](packaging/README.md) for side-by-side installation,
settings migration, and the COSMIC portal build.
