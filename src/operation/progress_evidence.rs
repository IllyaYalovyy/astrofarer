//! Visual evidence for the progress display: frames of the real panel row and footer body,
//! rendered headlessly while real operations run on disposable files.
//!
//! The cases are a generator, not regression tests, and take about a minute each: the copies are
//! slowed down to a few MiB per second, so that there is time to watch them, and the data stays
//! small (see [`footprint`]). They are only built when `build.rs` sees `PROGRESS_EVIDENCE`:
//!
//! ```text
//! PROGRESS_EVIDENCE=1 KTASK_ARTIFACT_DIR=<dir> ICED_TEST_BACKEND=tiny-skia \
//!     cargo test --package astrofarer --lib progress_evidence -- --test-threads=1
//! ```
//!
//! Each case writes regular files directly into `<dir>`, named `progress-<case>-...`:
//! `frame-NN-<renderer>.png` about once per second, `poll.log` with one line per 100 ms poll,
//! and `summary.txt`. The frames are renders of the view functions, not captures of a window
//! of the application. The budget test below runs in every build.

const MIB: u64 = 1024 * 1024;

// Sizes of the fixtures and the speed their copies are slowed to. The throttle makes each case
// last about ten seconds, so the data can stay small.
const LARGE_FILE: u64 = 48 * MIB;
const MIXED_SMALL_FILES: u64 = 3_000;
const MIXED_BIG_FILE: u64 = 16 * MIB;
const PAUSE_FILE: u64 = 48 * MIB;
const MOVE_PHOTOS: u64 = 1_000;
const MOVE_VIDEO: u64 = 32 * MIB;

/// Everything the cases write to temporary storage must stay within this.
const BUDGET_BYTES: u64 = 512 * MIB;
const BUDGET_FILES: u64 = 20_000;

/// Length of small file `n` of the mixed copy.
fn small_len(n: u64) -> u64 {
    1 + (n * 37) % 20_000
}

/// Length of photo `n` of the move.
fn photo_len(n: u64) -> u64 {
    1 + (n * 53) % 30_000
}

/// Bytes and files the four cases write in all, counting the sources and the copies of each, as
/// if none of them were sparse or cleaned up.
fn footprint() -> (u64, u64) {
    let mixed = (0..MIXED_SMALL_FILES).map(small_len).sum::<u64>() + MIXED_BIG_FILE;
    let photos = (0..MOVE_PHOTOS).map(photo_len).sum::<u64>() + MOVE_VIDEO;
    let bytes = LARGE_FILE + mixed + PAUSE_FILE + photos;
    let files = 1 + (MIXED_SMALL_FILES + 1) + 1 + (MOVE_PHOTOS + 1);
    // Sources and copies
    (2 * bytes, 2 * files)
}

#[test]
fn default_fixtures_stay_within_the_storage_budget() {
    let (bytes, files) = footprint();
    assert!(bytes < BUDGET_BYTES, "{bytes} bytes");
    assert!(files < BUDGET_FILES, "{files} files");
}

/// The cases themselves: only built for evidence runs.
#[cfg(progress_evidence)]
mod cases {
    use super::*;

    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use cosmic::iced::futures::StreamExt;
    use cosmic::iced::futures::channel::mpsc;
    use cosmic::iced::{Length, Size};
    use cosmic::widget;
    use tempfile::TempDir;
    use tokio::sync::Mutex as TokioMutex;

    use crate::app::{DialogPage, Message};
    use crate::operation::progress_text::{ProgressTracker, Rates, combined_rate_text};
    use crate::operation::progress_view::{footer_body, pending_row};
    use crate::operation::{
        Controller, ControllerState, Operation, OperationError, OperationSelection, ReplaceResult,
    };

    const POLL: Duration = Duration::from_millis(100);
    const FRAME_EVERY: Duration = Duration::from_secs(1);
    const FRAME_SIZE: Size = Size::new(520.0, 330.0);

    /// A name longer than the 48 characters an item name is shown with.
    const LONG_NAME: &str =
        "annual-recordings-of-the-whole-expedition-2019-to-2024-master-copy.mkv";

    const LARGE_FILE_RATE: u64 = 5 * MIB;
    const MIXED_RATE: u64 = 4 * MIB;
    const PAUSE_RATE: u64 = 6 * MIB;
    const MOVE_RATE: u64 = 4 * MIB;

    /// Slows copies down to `rate` bytes per second until dropped.
    struct Throttle;

    impl Throttle {
        fn to(rate: u64) -> Self {
            crate::operation::recursive::COPY_THROTTLE
                .store(rate, std::sync::atomic::Ordering::Relaxed);
            Self
        }
    }

    impl Drop for Throttle {
        fn drop(&mut self) {
            crate::operation::recursive::COPY_THROTTLE
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// A file of `len` zero bytes that takes no space until it is copied.
    fn sparse_file(path: &Path, len: u64) {
        fs::File::create(path).unwrap().set_len(len).unwrap();
    }

    /// Where the files of one case go: directly into the artifact directory, with the case in their
    /// names.
    struct Evidence {
        dir: PathBuf,
        prefix: String,
    }

    impl Evidence {
        /// Files of `case`, with any left from an earlier run removed so that frames are written
        /// fresh. Other files in the directory are left alone.
        fn new(case: &str) -> Self {
            let dir = PathBuf::from(
                std::env::var_os("KTASK_ARTIFACT_DIR")
                    .expect("set KTASK_ARTIFACT_DIR to the folder the evidence is written to"),
            );
            let prefix = format!("progress-{case}-");
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    fs::remove_file(entry.path()).unwrap();
                }
            }
            Self { dir, prefix }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.join(format!("{}{name}", self.prefix))
        }
    }

    /// Runs `op` to its end on a thread of its own, as the application does on its operation thread.
    fn spawn_operation(
        op: Operation,
        controller: Controller,
    ) -> thread::JoinHandle<Result<OperationSelection, OperationError>> {
        thread::spawn(move || {
            compio::runtime::RuntimeBuilder::new()
                .build()
                .unwrap()
                .block_on(async move {
                    let (tx, mut rx) = mpsc::channel(1);
                    // The sender goes away with the operation, which ends the answers below
                    let perform =
                        async move { op.perform(&Arc::new(TokioMutex::new(tx)), controller).await };
                    // Nothing in a fresh folder conflicts, but a reply must not block the operation
                    let answer = async {
                        while let Some(msg) = rx.next().await {
                            if let Message::DialogPush(DialogPage::Replace { tx, .. }, _) = msg {
                                let _ = tx.send(ReplaceResult::Cancel).await;
                            }
                        }
                    };
                    cosmic::iced::futures::future::join(answer, perform).await.1
                })
        })
    }

    /// Draws the panel row and the footer body of `op` into `frame-<index>` of `out`.
    fn render_frame(
        out: &Evidence,
        index: usize,
        op: &Operation,
        controller: &Controller,
        rates: &Rates,
    ) {
        let status = controller.status();
        let row = pending_row(0, op, controller, rates);
        let footer = footer_body(
            op.pending_text(controller.progress(), status),
            controller.progress(),
            controller.is_paused(),
            1,
            combined_rate_text([rates], status),
        );
        let view: cosmic::Element<'_, Message> = widget::column::with_children([
            widget::container(row).padding(12).into(),
            widget::container(footer).width(Length::Fill).into(),
        ])
        .into();
        let mut ui =
            iced_test::Simulator::with_size(iced_test::core::Settings::default(), FRAME_SIZE, view);
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render a frame")
            .matches_image(out.path(&format!("frame-{index:02}")))
            .expect("write a frame");
    }

    /// What a case did, for the summary.
    struct Run {
        elapsed: Duration,
        frames: usize,
        longest_stall: Duration,
        result: Result<OperationSelection, OperationError>,
    }

    /// Runs `op`, polling every 100 ms as the application does and rendering a frame about once
    /// per second. `script` runs after each poll with the time since the start and may pause or
    /// resume the operation; it also may ask for a frame at once by returning `true`.
    fn run_case(
        out: &Evidence,
        op: Operation,
        mut script: impl FnMut(Duration, &Controller, &Rates) -> bool,
    ) -> Run {
        let controller = Controller::default();
        let handle = spawn_operation(op.clone(), controller.clone());
        let mut tracker = ProgressTracker::default();
        let mut log = fs::File::create(out.path("poll.log")).unwrap();
        writeln!(
        log,
        "elapsed_ms state bar bytes_done total_bytes files_done total_files speed_bps remaining_s item"
    )
    .unwrap();
        let start = Instant::now();
        let mut last_frame: Option<Instant> = None;
        let mut frames = 0;
        let mut last_bar = 0.0f32;
        let mut moved_at = start;
        let mut longest_stall = Duration::ZERO;
        let mut backwards = Vec::new();
        loop {
            thread::sleep(POLL);
            let finished = handle.is_finished();
            let snapshot = controller.snapshot();
            let state = controller.state();
            let status = controller.status();
            // The same call the application's tick makes
            tracker.update(&snapshot, status);
            let bar = controller.progress();
            let now = Instant::now();
            let elapsed = now - start;
            if bar < last_bar {
                backwards.push((elapsed, last_bar, bar));
            }
            if bar > last_bar || state == ControllerState::Paused {
                longest_stall = longest_stall.max(now - moved_at);
                moved_at = now;
            }
            last_bar = last_bar.max(bar);
            let rates = tracker.rates();
            writeln!(
                log,
                "{} {:?} {:.4} {} {:?} {} {:?} {} {} {}",
                elapsed.as_millis(),
                status,
                bar,
                snapshot.bytes_done,
                snapshot.total_bytes,
                snapshot.files_done,
                snapshot.total_files,
                rates
                    .speed
                    .map_or("-".into(), |speed| format!("{speed:.0}")),
                rates
                    .remaining
                    .map_or("-".into(), |left| left.as_secs().to_string()),
                snapshot
                    .current_path
                    .as_deref()
                    .map_or("-".into(), |path| path.display().to_string()),
            )
            .unwrap();
            let wanted = script(elapsed, &controller, rates);
            tracker.update(&controller.snapshot(), controller.status());
            let due = last_frame.is_none_or(|at| now - at >= FRAME_EVERY);
            if wanted || due || finished {
                render_frame(out, frames, &op, &controller, tracker.rates());
                frames += 1;
                last_frame = Some(now);
            }
            if finished {
                break;
            }
        }
        let elapsed = start.elapsed();
        assert!(
            backwards.is_empty(),
            "the bar moved backwards: {backwards:?}"
        );
        Run {
            elapsed,
            frames,
            longest_stall,
            result: handle.join().expect("the operation thread panicked"),
        }
    }

    impl Run {
        /// Fails the test with the operation's error unless it succeeded.
        fn succeeded(&self, what: &str) {
            if let Err(err) = &self.result {
                panic!("{what} failed: {err}");
            }
        }
    }

    fn device(path: &Path) -> u64 {
        fs::metadata(path).unwrap().dev()
    }

    /// Writes `summary.txt` with what was run, where and how it ended.
    fn write_summary(out: &Evidence, case: &str, fixture: &str, run: &Run) {
        let rev = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .unwrap_or_default();
        let dirty = std::process::Command::new("git")
            .args(["status", "--short"])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).lines().count())
            .unwrap_or_default();
        let renderer = std::env::var("ICED_TEST_BACKEND").unwrap_or_else(|_| "default".into());
        let summary = format!(
            "case: {case}\nrevision: {rev} (+{dirty} changed paths in the worktree)\n\
         renderer requested: {renderer}\nfixture: {fixture}\n\
         duration: {:.1} s\nframes: {}\nlongest time without the bar moving: {:.1} s\n\
         operation result: {}\n\
         note: headless renders of the panel row and footer body, not a window capture\n",
            run.elapsed.as_secs_f32(),
            run.frames,
            run.longest_stall.as_secs_f32(),
            if run.result.is_ok() { "ok" } else { "error" },
        );
        fs::write(out.path("summary.txt"), summary).unwrap();
    }

    /// A folder to copy from and one to copy to.
    fn fixture() -> (TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        (tmp, from, to)
    }

    #[test]
    fn single_file_copy() {
        let out = Evidence::new("single-file-copy");
        let (_tmp, from, to) = fixture();
        let file = from.join(LONG_NAME);
        sparse_file(&file, LARGE_FILE);
        let _slow = Throttle::to(LARGE_FILE_RATE);

        let run = run_case(
            &out,
            Operation::Copy {
                paths: vec![file],
                to: to.clone(),
                verify: false,
            },
            |_, _, _| false,
        );

        run.succeeded("the copy");
        assert_eq!(fs::metadata(to.join(LONG_NAME)).unwrap().len(), LARGE_FILE);
        write_summary(
            &out,
            "single-file copy",
            &format!(
                "one file of {LARGE_FILE} bytes, name of {} characters, copy slowed to {LARGE_FILE_RATE} B/s",
                LONG_NAME.len()
            ),
            &run,
        );
    }

    #[test]
    fn many_small_files_copy() {
        let out = Evidence::new("many-small-files-copy");
        let (_tmp, from, to) = fixture();
        let folder = from.join("mixed");
        let mut bytes = MIXED_BIG_FILE;
        for n in 0..MIXED_SMALL_FILES {
            let sub = folder.join(format!("d{}", n % 50));
            fs::create_dir_all(&sub).unwrap();
            let len = small_len(n);
            fs::write(
                sub.join(format!("small-file-{n:05}.txt")),
                vec![b's'; len as usize],
            )
            .unwrap();
            bytes += len;
        }
        sparse_file(&folder.join("one-large-file.bin"), MIXED_BIG_FILE);
        let _slow = Throttle::to(MIXED_RATE);

        let run = run_case(
            &out,
            Operation::Copy {
                paths: vec![folder],
                to: to.clone(),
                verify: false,
            },
            |_, _, _| false,
        );

        run.succeeded("the copy");
        let copied = walkdir::WalkDir::new(to.join("mixed"))
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .count() as u64;
        assert_eq!(copied, MIXED_SMALL_FILES + 1);
        write_summary(
            &out,
            "many small files copy",
            &format!(
                "{MIXED_SMALL_FILES} small files and one of {MIXED_BIG_FILE} bytes, {bytes} bytes in all, \
             copy slowed to {MIXED_RATE} B/s"
            ),
            &run,
        );
    }

    #[test]
    fn pause_and_resume() {
        let out = Evidence::new("pause-and-resume");
        let (_tmp, from, to) = fixture();
        let file = from.join(LONG_NAME);
        sparse_file(&file, PAUSE_FILE);
        let _slow = Throttle::to(PAUSE_RATE);

        // Pause once it has moved for a while, hold for five seconds, then resume
        let mut paused_at: Option<Duration> = None;
        let mut resumed_at: Option<Duration> = None;
        let mut speeds = (None, None);
        let run = run_case(
            &out,
            Operation::Copy {
                paths: vec![file],
                to: to.clone(),
                verify: false,
            },
            |elapsed, controller, rates| match (paused_at, resumed_at) {
                (None, _) if elapsed >= Duration::from_secs(3) => {
                    speeds.0 = rates.speed;
                    controller.pause();
                    paused_at = Some(elapsed);
                    true
                }
                (Some(at), None) if elapsed >= at + Duration::from_secs(5) => {
                    controller.unpause();
                    resumed_at = Some(elapsed);
                    true
                }
                (_, Some(at)) if elapsed >= at + Duration::from_secs(2) => {
                    speeds.1 = speeds.1.or(rates.speed);
                    false
                }
                _ => false,
            },
        );

        run.succeeded("the copy");
        assert!(
            paused_at.is_some(),
            "the copy ended before it could be paused"
        );
        assert_eq!(fs::metadata(to.join(LONG_NAME)).unwrap().len(), PAUSE_FILE);
        write_summary(
            &out,
            "pause and resume",
            &format!(
                "one file of {PAUSE_FILE} bytes, copy slowed to {PAUSE_RATE} B/s; paused at {paused_at:?}, \
             resumed at {resumed_at:?}; speed before the pause {:?} B/s, about two seconds after \
             the resume {:?} B/s",
                speeds.0, speeds.1
            ),
            &run,
        );
    }

    #[test]
    fn cross_device_move() {
        let out = Evidence::new("cross-device-move");
        // A tmpfs holds the sources, the temporary directory of the test (on disk) the destination
        let source_root = tempfile::tempdir_in("/dev/shm").expect("a tmpfs at /dev/shm");
        let target_root = tempfile::tempdir().unwrap();
        let (src_dev, dst_dev) = (device(source_root.path()), device(target_root.path()));
        assert_ne!(
            src_dev, dst_dev,
            "source and destination must be on different devices"
        );

        let folder = source_root.path().join("trip");
        fs::create_dir_all(folder.join("photos")).unwrap();
        let photo = |n: u64| vec![(n % 251) as u8; photo_len(n) as usize];
        for n in 0..MOVE_PHOTOS {
            fs::write(
                folder.join("photos").join(format!("photo-{n:04}.jpg")),
                photo(n),
            )
            .unwrap();
        }
        sparse_file(&folder.join("video.mkv"), MOVE_VIDEO);
        let to = target_root.path().join("destination");
        fs::create_dir_all(&to).unwrap();
        let _slow = Throttle::to(MOVE_RATE);

        let run = run_case(
            &out,
            Operation::Move {
                paths: vec![folder.clone()],
                to: to.clone(),
                cross_device_copy: false,
                verify: false,
            },
            |_, _, _| false,
        );

        run.succeeded("the move");
        assert!(!folder.exists(), "the sources are removed");
        let moved = to.join("trip");
        assert_eq!(
            fs::metadata(moved.join("video.mkv")).unwrap().len(),
            MOVE_VIDEO
        );
        for n in 0..MOVE_PHOTOS {
            let bytes = fs::read(moved.join("photos").join(format!("photo-{n:04}.jpg"))).unwrap();
            assert_eq!(bytes, photo(n));
        }
        write_summary(
            &out,
            "cross-device move",
            &format!(
                "{MOVE_PHOTOS} photos and one file of {MOVE_VIDEO} bytes from /dev/shm (device {src_dev}) \
             to the temporary directory (device {dst_dev}), move slowed to {MOVE_RATE} B/s"
            ),
            &run,
        );
    }
}
