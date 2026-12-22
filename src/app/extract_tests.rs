use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::operation::Controller;
use crate::operation::progress_text::Phase;
use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::mouse::{Button, Event as MouseEvent};
use cosmic::iced::{Event, Point, Size};
use std::io::Write;
use std::time::Duration;

// Made by Info-ZIP and by GNU tar with gzip, not by the crates that read them
const ZIP: &[u8] = include_bytes!("../../samples/archive/fixture.zip");
const TGZ: &[u8] = include_bytes!("../../samples/archive/fixture.tar.gz");

/// Selects only `name` in the active tab.
fn select(app: &mut App, dir: &Path, name: &str) {
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    let (_, items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
    tab.set_items(items);
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.name == name;
    }
}

#[test]
fn leftover_of_a_cancelled_operation_is_still_shown() {
    use crate::operation::destination::left_behind;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("a.zip"), "").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);
    select(&mut app, dir, "a.zip");

    let id = app.pending_operation_id;
    let _queued = app.update(Message::ExtractHere(None));
    let (_, controller) = app.pending_operations[&id].clone();
    let _ = app.update(Message::PendingCancel(id));
    let error = left_behind(
        OperationError::from_state(crate::operation::ControllerState::Cancelled, &controller),
        &dir.join(".left.part"),
    );
    let _ = app.update(Message::PendingError(id, error));

    let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
        panic!("the leftover is not shown");
    };
    assert_eq!(ids, &[id]);
    assert!(app.failed_operations[&id].2.contains(".left.part"));
}

/// Cancel the queued copy through its real panel button while the GIO worker has not sent
/// any progress. Exercise both an actual cancellation reply and a missing reply.
#[cfg(feature = "gvfs")]
#[test]
fn gio_copy_cancels_without_progress_and_reports_the_reply() {
    use crate::operation::recursive::{Context, Method};
    use gio::prelude::CancellableExt;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    for answer in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("photo.jpg");
        let destination = tmp.path().join("phone");
        fs::create_dir(&destination).unwrap();
        fs::write(&source, b"original").unwrap();
        let target = destination.join("photo.jpg");
        let mut app = app_in(tmp.path());
        let id = app.pending_operation_id;
        let _queued = app.update(Message::PasteContents(
            destination,
            ClipboardPaste {
                kind: ClipboardKind::Copy,
                paths: vec![source.clone()],
            },
        ));
        let (_, controller) = app.pending_operations[&id].clone();
        let (entered, ready) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let (done, result) = std::sync::mpsc::channel();
        let (from, to) = (source.clone(), target.clone());
        let worker = std::thread::spawn(move || {
            let mut ctx = Context::new(controller);
            ctx.force_gio_copy = true;
            ctx.before_gio_start = Some(Box::new(move |cancellable| {
                entered.send(()).unwrap();
                let start = std::time::Instant::now();
                while !cancellable.is_cancelled() {
                    assert!(start.elapsed() < Duration::from_secs(10));
                    std::thread::sleep(Duration::from_millis(1));
                }
                if !answer {
                    // Hold the real GIO call beyond the cancellation deadline.
                    held.recv_timeout(Duration::from_secs(15)).unwrap();
                }
            }));
            let error = compio::runtime::Runtime::new()
                .unwrap()
                .block_on(ctx.recursive_copy_or_move([(from, to)], Method::Copy))
                .err()
                .expect("cancellation must stop the copy job");
            done.send(error).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        if !answer {
            // Another writer may leave data under the requested name while the job waits.
            fs::write(&target, b"possible partial").unwrap();
        }
        let pause = click_below_title(&app, id, 72.0, PANEL.height).unwrap();
        assert!(matches!(pause, Message::PendingPause(sent, true) if sent == id));
        let _ = app.update(pause);
        assert_eq!(
            app.pending_operations[&id].1.status(),
            ControllerStatus::Pausing
        );
        let cancel = click_below_title(&app, id, 36.0, PANEL.height).unwrap();
        assert!(matches!(cancel, Message::PendingCancel(sent) if sent == id));
        let _ = app.update(cancel);
        if !answer {
            panel_text(&app, &fl!("job-cancelling"));
            render_panel(&app, "gio-cancelling");
        }
        let error = result.recv_timeout(Duration::from_secs(12)).unwrap();
        if answer {
            assert!(
                matches!(error.kind, OperationErrorType::LeftBehind(_)),
                "{error}"
            );
            assert!(error.to_string().contains("confirmed cancellation"));
        } else {
            assert!(
                matches!(error.kind, OperationErrorType::Unconfirmed(_)),
                "{error}"
            );
            assert!(error.to_string().contains("destination may still change"));
            assert!(error.to_string().contains("Check it before retrying"));
            assert_eq!(fs::read(&target).unwrap(), b"possible partial");
            release.send(()).unwrap();
        }
        worker.join().unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert!(error.to_string().contains(&target.display().to_string()));
        assert!(error.to_string().contains(&source.display().to_string()));
        let _ = app.update(Message::PendingError(id, error));
        assert!(
            matches!(app.dialog_pages.front(), Some(DialogPage::FailedOperations(ids)) if ids == &[id])
        );
        assert_eq!(
            app.failed_operations[&id].1.1,
            if answer {
                ControllerStatus::Cancelled
            } else {
                ControllerStatus::Failed
            }
        );
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            let name = if answer {
                "gio-cancel-confirmed.png"
            } else {
                "gio-cancel-unconfirmed.png"
            };
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(700.0, 420.0),
                Application::dialog(&app).expect("the cancellation result is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join(name))
            .expect("write the dialog render");
        }
    }
}

/// The service can reject an operation even if it has written a file. Its refusal and the
/// advice about the partial copy must both survive to the dialog.
#[cfg(feature = "gvfs")]
#[test]
fn gio_unsupported_copy_explains_refusal_and_safe_next_step() {
    use crate::operation::recursive::{Context, Method};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("photo.jpg");
    let destination = tmp.path().join("phone");
    fs::create_dir(&destination).unwrap();
    fs::write(&source, b"original").unwrap();
    let target = destination.join("photo.jpg");

    let mut app = app_in(tmp.path());
    let id = app.pending_operation_id;
    let _queued = app.update(Message::PasteContents(
        destination,
        ClipboardPaste {
            kind: ClipboardKind::Copy,
            paths: vec![source.clone()],
        },
    ));
    let (_, controller) = app.pending_operations[&id].clone();
    let mut ctx = Context::new(controller);
    ctx.force_gio_copy = true;
    ctx.gio_error = Some(gio::IOErrorEnum::NotSupported);
    let error = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(ctx.recursive_copy_or_move([(source.clone(), target.clone())], Method::Copy))
        .err()
        .expect("the file service refused the copy");
    assert!(matches!(error.kind, OperationErrorType::LeftBehind(_)));
    assert_eq!(fs::read(&source).unwrap(), b"original");
    assert_eq!(fs::read(&target).unwrap(), b"original");

    let _ = app.update(Message::PendingError(id, error));
    assert!(
        matches!(app.dialog_pages.front(), Some(DialogPage::FailedOperations(ids)) if ids == &[id])
    );
    let cause = &app.failed_operations[&id].2;
    let path = target.display().to_string();
    assert!(
        cause.contains(&fl!("gio-copy-unsupported", path = path.clone())),
        "{cause}"
    );
    assert!(
        cause.contains("Try copying to a different location."),
        "{cause}"
    );
    assert!(
        cause.contains(&fl!("partial-left-behind", path = path)),
        "{cause}"
    );
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(700.0, 420.0),
            Application::dialog(&app).expect("the refusal is shown"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join("gio-copy-unsupported.png"))
        .expect("write the dialog render");
    }
}

/// Root of the fixture of [`interrupted_copy_child`].
const INTERRUPTED_VAR: &str = "ASTROFARER_TEST_INTERRUPTED_COPY";
const INTERRUPTED_LEN: usize = 2 * 1024 * 1024;

/// Run as a process of its own by [`kill_a_copy`]: pastes `source/big.bin` into `target`
/// and stays half way until it is killed. With a folder `source/tree`, that and
/// `source/after.txt` are pasted before and after it.
#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn interrupted_copy_child() {
    use crate::operation::copy_checkpoint::test_store::Recording;
    use crate::operation::reader::throttle::Throttle;

    let Some(root) = std::env::var_os(INTERRUPTED_VAR).map(PathBuf::from) else {
        return;
    };
    // Not to be left behind, should the test that started it be stopped
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(60));
        std::process::exit(1);
    });
    let _recording = Recording::new(&root.join("target"), &root.join("state"));
    let _held = Throttle::holding(&root.join("source"), INTERRUPTED_LEN as u64 / 2);
    let mut paths = vec![root.join("source/big.bin")];
    if root.join("source/tree").is_dir() {
        paths.insert(0, root.join("source/tree"));
        paths.push(root.join("source/after.txt"));
    }
    let copy = Operation::Copy {
        paths,
        to: root.join("target"),
        verify: root.join("verify").exists(),
    };
    let _ = perform(copy, Controller::default());
    panic!("the copy was to be killed");
}

type Performed = std::thread::JoinHandle<Result<OperationSelection, OperationError>>;

/// Runs the operation on a thread of its own. Gives its result and what it asks.
fn start(operation: Operation, controller: Controller) -> (Performed, mpsc::Receiver<Message>) {
    let (tx, asked) = mpsc::channel(1);
    let performed = std::thread::spawn(move || {
        compio::runtime::Runtime::new().unwrap().block_on(async {
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            operation.perform(&tx, controller).await
        })
    });
    (performed, asked)
}

fn perform(
    operation: Operation,
    controller: Controller,
) -> Result<OperationSelection, OperationError> {
    start(operation, controller).0.join().unwrap()
}

/// Starts a copy in another process and kills it once part of it is recorded, as a crash or
/// the end of the session would.
fn kill_a_copy(root: &Path) {
    use crate::operation::copy_checkpoint::{Checkpoint, interrupted};

    /// Kills the process however this function ends.
    struct Killed(std::process::Child);
    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "app::extract_tests::interrupted_copy_child",
        ])
        .env(INTERRUPTED_VAR, root)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut child = Killed(child);
    let state = root.join("state");
    // Only records, not the files they are staged in before replacing one
    let recorded = || {
        fs::read_dir(&state).into_iter().flatten().any(|entry| {
            let path = entry.unwrap().path();
            path.extension().is_some_and(|ext| ext == "checkpoint")
                && Checkpoint::load(&path)
                    .is_ok_and(|saved| saved.confirmed() >= INTERRUPTED_LEN as u64 / 4)
        })
    };
    let start = std::time::Instant::now();
    while !recorded() {
        assert!(child.0.try_wait().unwrap().is_none(), "the copy ended");
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "nothing recorded"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // A copy that is running is not offered
    assert_eq!(interrupted(&state), []);
    // Sends SIGKILL, which gives the copy no chance to clean up
    drop(child);
}

/// Clicks the button `label` of the operations panel.
fn click_panel(app: &App, label: &str) -> Message {
    let at = panel_text(app, label).center();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.edit_history(),
    );
    ui.point_at(at);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
    let _ = ui.simulate(iced_test::simulator::click());
    ui.into_messages().next().expect("the button does nothing")
}

fn panel_shows(app: &App, text: &str) -> bool {
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.edit_history(),
    )
    .find(text.to_owned())
    .is_ok()
}

/// Every file below `dir` with its content.
fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| (entry.path().to_path_buf(), fs::read(entry.path()).unwrap()))
        .collect();
    files.sort();
    files
}

#[test]
fn a_copy_killed_midway_is_offered_after_a_restart_to_resume_or_discard() {
    use crate::operation::copy_checkpoint::interrupted;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Resume,
        ResumeVerified,
        Discard,
        /// The source changed, so only discarding is left
        Changed,
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();

    for case in [
        Case::Resume,
        Case::ResumeVerified,
        Case::Discard,
        Case::Changed,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (source, target, state) =
            (root.join("source"), root.join("target"), root.join("state"));
        for dir in [&source, &target, &state] {
            fs::create_dir(dir).unwrap();
        }
        if case == Case::ResumeVerified {
            fs::write(root.join("verify"), "").unwrap();
        }
        fs::write(source.join("big.bin"), &data).unwrap();
        // Neighbors that look like what a copy leaves, and are not part of this one
        fs::write(target.join("big.bin.bak"), "mine").unwrap();
        fs::write(target.join(".astrofarer-other.part"), "another").unwrap();
        fs::write(state.join("notes"), "mine").unwrap();
        let unrelated = contents(&target);

        kill_a_copy(root);
        let destination = target.join("big.bin");
        // The name is held, and the data is in the partial file
        assert_eq!(fs::read(&destination).unwrap(), b"", "{case:?}");
        assert_eq!(contents(&target).len(), 4, "{case:?}");

        // The application started afterwards
        let copies = interrupted(&state);
        let [copy] = &copies[..] else {
            panic!("{case:?}: {copies:?}");
        };
        assert_eq!(copy.source, source.join("big.bin"));
        assert_eq!(copy.destination, destination);
        assert_eq!(copy.size, data.len() as u64);
        assert!(
            copy.copied >= data.len() as u64 / 4 && copy.copied < copy.size,
            "{copy:?}"
        );
        assert_eq!(copy.verify, case == Case::ResumeVerified);
        let mut app = app_in(root);
        let _toast = app.update(Message::InterruptedCopies(copies.clone(), true));
        panel_text(&app, &fl!("interrupted-copies"));
        let title = Operation::ResumeCopy(copy.clone()).job().unwrap().0;
        panel_text(&app, &title);
        if case == Case::Resume {
            render_panel(&app, "recovery-offered.png");
        }

        if case == Case::Changed {
            fs::write(source.join("big.bin"), "rewritten").unwrap();
            let id = app.pending_operation_id;
            let click = click_panel(&app, &fl!("resume"));
            let _queued = app.update(click);
            let (operation, controller) = app.pending_operations[&id].clone();
            let error = perform(operation, controller).unwrap_err();
            let _ = app.update(Message::PendingError(id, error));
            assert!(matches!(
                app.dialog_pages.front(),
                Some(DialogPage::FailedOperations(ids)) if ids[..] == [id]
            ));
            // Still offered, as it was
            assert_eq!(interrupted(&state), copies);
            assert_eq!(fs::read(&destination).unwrap(), b"");
            assert_eq!(contents(&target).len(), 4);
            panel_text(&app, &title);
            render_panel(&app, "recovery-resume-failed.png");
        }

        let resume = matches!(case, Case::Resume | Case::ResumeVerified);
        let label = if resume {
            fl!("resume")
        } else {
            fl!("discard")
        };
        let id = app.pending_operation_id;
        let click = click_panel(&app, &label);
        assert!(match &click {
            Message::ResumeCopy(chosen) => resume && chosen == copy,
            Message::DiscardCopy(chosen) => !resume && chosen == copy,
            _ => false,
        });
        let _queued = app.update(click.clone());
        // A second click that was on its way starts nothing
        let _again = app.update(click);
        assert_eq!(app.pending_operations.len(), 1);
        assert!(!panel_shows(&app, &fl!("interrupted-copies")));
        let (operation, controller) = app.pending_operations[&id].clone();
        let done = perform(operation, controller).unwrap();
        let _ = app.update(Message::PendingComplete(id, done));

        assert!(app.interrupted_copies.is_empty());
        assert!(!panel_shows(&app, &fl!("interrupted-copies")));
        assert_eq!(interrupted(&state), []);
        let left: Vec<_> = contents(&state)
            .into_iter()
            .filter(|(path, _)| path.extension().is_some_and(|ext| ext == "checkpoint"))
            .collect();
        assert_eq!(left, []);
        assert_eq!(fs::read(state.join("notes")).unwrap(), b"mine");
        let mut expected = unrelated.clone();
        if resume {
            expected.push((destination, data.clone()));
            expected.sort();
            assert_eq!(fs::read(source.join("big.bin")).unwrap(), data);
        } else if case == Case::Discard {
            assert_eq!(fs::read(source.join("big.bin")).unwrap(), data);
        }
        assert_eq!(contents(&target), expected, "{case:?}");
        if case == Case::Resume {
            render_panel(&app, "recovery-resumed.png");
        }
    }
}

/// What changes if a file is written again, replaced or given other attributes.
fn untouched(path: &Path) -> (u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path).unwrap();
    (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
}

#[test]
#[ignore = "Flaky: under load a checkpoint is sometimes left in the state folder after resuming; see #653"]
fn a_tree_copy_killed_midway_resumes_without_copying_valid_files_again() {
    use crate::operation::ReplaceResult;
    use crate::operation::copy_checkpoint::interrupted;
    use crate::operation::reader::throttle::Throttle;
    use std::os::unix::fs::MetadataExt;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Resume,
        ResumeVerified,
        /// Resuming is cancelled once, then done again
        CancelThenResume,
        Discard,
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
    let small = [
        "tree/keep.txt",
        "tree/sub/nested.txt",
        "tree/deleted.txt",
        "tree/source-changed.txt",
        "tree/copy-edited.txt",
    ];

    for case in [
        Case::Resume,
        Case::ResumeVerified,
        Case::CancelThenResume,
        Case::Discard,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (source, target, state) =
            (root.join("source"), root.join("target"), root.join("state"));
        fs::create_dir_all(source.join("tree/sub")).unwrap();
        for dir in [&target, &state] {
            fs::create_dir(dir).unwrap();
        }
        if case == Case::ResumeVerified {
            fs::write(root.join("verify"), "").unwrap();
        }
        for name in small {
            fs::write(source.join(name), format!("content of {name}")).unwrap();
        }
        std::os::unix::fs::symlink("keep.txt", source.join("tree/link")).unwrap();
        fs::write(source.join("big.bin"), &data).unwrap();
        fs::write(source.join("after.txt"), "after").unwrap();

        kill_a_copy(root);

        // The application started afterwards offers the job once, not its large file too
        let copies = interrupted(&state);
        let [copy] = &copies[..] else {
            panic!("{case:?}: {copies:?}");
        };
        let tree = copy.tree.as_ref().expect("a copy of several files");
        assert_eq!(
            tree.destinations,
            ["tree", "big.bin", "after.txt"].map(|name| target.join(name))
        );
        assert_eq!(tree.files, small.len() + 1, "{case:?}");
        assert_eq!(copy.verify, case == Case::ResumeVerified);
        assert!(!target.join("after.txt").exists());
        assert_eq!(fs::read(target.join("big.bin")).unwrap(), b"");
        let partial = fs::read_dir(&target)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "part"))
            .expect("a partial file");
        let partial_inode = fs::metadata(&partial).unwrap().ino();

        let mut app = app_in(root);
        let _toast = app.update(Message::InterruptedCopies(copies.clone(), true));
        let title = Operation::ResumeCopy(copy.clone()).job().unwrap().0;
        panel_text(&app, &title);
        panel_text(&app, &fl!("interrupted-tree-progress", files = tree.files));
        if case == Case::Resume {
            render_panel(&app, "recovery-tree-offered.png");
        }

        let kept = ["tree/keep.txt", "tree/sub/nested.txt", "tree/link"]
            .map(|name| (target.join(name), untouched(&target.join(name))));
        fs::remove_file(target.join("tree/deleted.txt")).unwrap();
        fs::write(source.join("tree/source-changed.txt"), "new in the source").unwrap();
        fs::write(target.join("tree/copy-edited.txt"), "edited by the user").unwrap();
        fs::write(source.join("tree/added.txt"), "added").unwrap();

        if case == Case::Discard {
            let id = app.pending_operation_id;
            let click = click_panel(&app, &fl!("discard"));
            let _queued = app.update(click);
            let (operation, controller) = app.pending_operations[&id].clone();
            let done = perform(operation, controller).unwrap();
            let _ = app.update(Message::PendingComplete(id, done));

            assert_eq!(interrupted(&state), []);
            assert_eq!(contents(&state), []);
            // Whole files stay; the empty file and the partial data of the large one go
            assert!(!target.join("big.bin").exists() && !partial.exists());
            assert!(!target.join("after.txt").exists());
            assert_eq!(contents(&target).len(), small.len() - 1);
            for (path, before) in &kept {
                assert_eq!(untouched(path), *before, "{path:?}");
            }
            continue;
        }

        // Resumes and answers the one question there is to ask, about the edited copy
        let resume = |app: &mut App, hold: bool| {
            let id = app.pending_operation_id;
            let click = click_panel(app, &fl!("resume"));
            let _queued = app.update(click);
            let (operation, controller) = app.pending_operations[&id].clone();
            let held = hold.then(|| Throttle::holding(&source, INTERRUPTED_LEN as u64 * 3 / 4));
            let (performed, mut asked) = start(operation, controller.clone());
            let started = std::time::Instant::now();
            let mut questions = Vec::new();
            while !performed.is_finished() {
                if let Ok(message) = asked.try_recv() {
                    let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = message else {
                        panic!("{message:?}");
                    };
                    questions.push(to.name.clone());
                    tx.try_send(ReplaceResult::Skip(false)).unwrap();
                }
                if held.is_some()
                    && controller.snapshot().bytes_done >= INTERRUPTED_LEN as u64 * 3 / 4
                {
                    controller.cancel();
                }
                assert!(started.elapsed() < Duration::from_secs(30), "stuck");
                std::thread::sleep(Duration::from_millis(2));
            }
            match performed.join().unwrap() {
                Ok(done) => {
                    let verified = done.verified;
                    let _ = app.update(Message::PendingComplete(id, done));
                    (questions, Some(verified))
                }
                Err(error) => {
                    let _ = app.update(Message::PendingError(id, error));
                    (questions, None)
                }
            }
        };

        if case == Case::CancelThenResume {
            // The walk order within the folder decides whether the question came first
            assert_eq!(resume(&mut app, true).1, None);
            assert_eq!(interrupted(&state).len(), 1);
            let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
        }
        let (questions, verified) = resume(&mut app, false);

        assert_eq!(questions, ["copy-edited.txt"], "{case:?}");
        let expected: Vec<_> = [
            ("after.txt", "after".into()),
            ("big.bin", data.clone()),
            ("tree/added.txt", "added".into()),
            ("tree/copy-edited.txt", "edited by the user".into()),
            ("tree/deleted.txt", "content of tree/deleted.txt".into()),
            ("tree/keep.txt", "content of tree/keep.txt".into()),
            ("tree/source-changed.txt", "new in the source".into()),
            (
                "tree/sub/nested.txt",
                "content of tree/sub/nested.txt".into(),
            ),
        ]
        .into_iter()
        .map(|(name, content): (&str, Vec<u8>)| (target.join(name), content))
        .collect();
        assert_eq!(contents(&target), expected, "{case:?}");
        for (path, before) in &kept {
            assert_eq!(untouched(path), *before, "{case:?}: {path:?}");
        }
        // The large file was continued from what was confirmed
        assert_eq!(
            fs::metadata(target.join("big.bin")).unwrap().ino(),
            partial_inode
        );
        if case == Case::ResumeVerified {
            // Every file but the skipped one
            assert_eq!(verified, Some(7));
        }
        assert_eq!(contents(&state), [], "{case:?}");
        assert!(app.interrupted_copies.is_empty());
        assert!(!panel_shows(&app, &fl!("interrupted-copies")));
        if case == Case::Resume {
            render_panel(&app, "recovery-tree-resumed.png");
        }
    }
}

/// Clicks `label` of the operations panel and runs what it starts to its end, reporting the
/// result as the application does. Gives the error shown, if any.
fn click_and_run(app: &mut App, label: &str) -> Option<String> {
    let id = app.pending_operation_id;
    let click = click_panel(app, label);
    let _queued = app.update(click);
    let (operation, controller) = app.pending_operations[&id].clone();
    match perform(operation, controller) {
        Ok(done) => {
            let _ = app.update(Message::PendingComplete(id, done));
            None
        }
        Err(error) => {
            let _ = app.update(Message::PendingError(id, error));
            Some(app.failed_operations[&id].2.clone())
        }
    }
}

#[test]
#[ignore = "Flaky: under parallel load the SourceChanged case sometimes records no interrupted copy; see #652"]
fn a_copy_cut_by_a_disconnect_is_kept_and_finishes_after_reconnecting() {
    use crate::operation::copy_checkpoint::test_store::Recording;
    use crate::operation::copy_checkpoint::{CONFIRM_EVERY, Checkpoint, interrupted};
    use crate::operation::destination::{Stage, fault::Disconnect};
    use crate::operation::reader::throttle::Throttle;
    use std::os::unix::fs::MetadataExt;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        LargeFile,
        /// The source is changed while disconnected
        SourceChanged,
        SmallFile,
        Folder,
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
    // Too small to be continued part way
    let small = data[..CONFIRM_EVERY as usize - 1].to_vec();

    for case in [
        Case::LargeFile,
        Case::SourceChanged,
        Case::SmallFile,
        Case::Folder,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (source, target, state, away) = (
            root.join("source"),
            root.join("target"),
            root.join("state"),
            root.join("away"),
        );
        fs::create_dir_all(source.join("folder")).unwrap();
        fs::create_dir(&target).unwrap();
        let (name, content) = match case {
            Case::SmallFile => ("small.bin", &small),
            Case::Folder => ("folder/big.bin", &data),
            Case::LargeFile | Case::SourceChanged => ("big.bin", &data),
        };
        fs::write(source.join(name), content).unwrap();
        let mut paths = vec![source.join(name)];
        if case == Case::Folder {
            fs::write(source.join("before.txt"), "before").unwrap();
            fs::write(source.join("after.txt"), "after").unwrap();
            paths = ["before.txt", "folder", "after.txt"]
                .map(|name| source.join(name))
                .to_vec();
        }
        let destination = target.join(name);
        let _recording = Recording::new(&target, &state);

        // The share goes away while the file is half copied
        let mut app = app_in(root);
        let id = app.pending_operation_id;
        let _queued = app.operation(Operation::Copy {
            paths,
            to: target.clone(),
            verify: false,
        });
        let (operation, controller) = app.pending_operations[&id].clone();
        let half = content.len() as u64 / 2;
        // A small file is written too quickly to stop in the middle: its share is gone
        // after the first piece
        let early = (case == Case::SmallFile).then(|| Disconnect::at(Stage::Write, &target));
        let held = early.is_none().then(|| Throttle::holding(&source, half));
        let (performed, _asked) = start(operation, controller.clone());
        let gone = early.unwrap_or_else(|| {
            wait_for_bytes(&controller, half);
            Disconnect::at(Stage::Write, &target)
        });
        if let Some(held) = &held {
            held.hold_at(u64::MAX);
        }
        let error = performed.join().unwrap().unwrap_err();
        assert!(gone.happened(), "{case:?}: {error}");
        let _ = app.update(Message::PendingError(id, error));
        drop(held);

        // The failure says that the copy is kept, and what happens to the cut off file
        let shown = app.failed_operations[&id].2.clone();
        let kept = fl!("copy-kept-for-retry", error = "");
        let kept = kept.lines().last().unwrap();
        assert!(shown.contains(kept), "{case:?}: {shown}");
        let path = destination.display().to_string();
        let note = if case == Case::SmallFile {
            let size = crate::format_size(CONFIRM_EVERY);
            fl!("copy-restarts-small", path = path, size = size)
        } else {
            fl!("copy-file-continues", path = path)
        };
        assert!(shown.contains(&note), "{case:?}: {shown}");
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::FailedOperations(ids)) if ids[..] == [id]
        ));

        // And it is listed once for retrying
        let copies = interrupted(&state);
        let [copy] = &copies[..] else {
            panic!("{case:?}: {copies:?}");
        };
        assert_eq!(
            copy.destination,
            target.join(match case {
                Case::Folder => "before.txt",
                _ => name,
            })
        );
        assert_eq!(
            copy.tree.is_some(),
            matches!(case, Case::SmallFile | Case::Folder)
        );
        if copy.tree.is_none() {
            assert!(copy.copied > 0 && copy.copied < copy.size, "{copy:?}");
        }
        let _ = app.update(Message::InterruptedCopies(copies.clone(), false));
        panel_text(&app, &fl!("interrupted-copies"));
        if case == Case::LargeFile {
            render_panel(&app, "disconnect-kept.png");
        }
        let partial = || {
            walkdir::WalkDir::new(&target)
                .into_iter()
                .map(Result::unwrap)
                .find(|entry| entry.path().extension().is_some_and(|ext| ext == "part"))
                .map(|entry| fs::metadata(entry.path()).unwrap().ino())
        };
        let partial_before = partial();
        assert_eq!(partial_before.is_some(), case != Case::SmallFile);
        let left = contents(&target);

        // Retried before the share is back: nothing changes, and it stays listed
        fs::rename(&target, &away).unwrap();
        let shown = click_and_run(&mut app, &fl!("resume")).expect("not connected");
        assert!(shown.contains(&fl!("reconnect-and-resume")), "{shown}");
        assert!(!target.exists());
        let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
        assert_eq!(app.interrupted_copies, copies, "{case:?}");
        fs::rename(&away, &target).unwrap();
        assert_eq!(contents(&target), left, "{case:?}");

        // The share goes away again while the copy is retried
        if case != Case::SourceChanged {
            let shown = click_and_run(&mut app, &fl!("resume")).expect("disconnected");
            assert!(
                shown.contains(&fl!("reconnect-and-resume")) || shown.contains(kept),
                "{case:?}: {shown}"
            );
            let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
            assert_eq!(app.interrupted_copies.len(), 1, "{case:?}");
        }

        // Back, with new device numbers as after mounting again
        drop(gone);
        if case == Case::LargeFile {
            Checkpoint::remounted(&copy.record).unwrap();
        }

        if case == Case::SourceChanged {
            fs::write(destination.with_file_name("other"), "mine").unwrap();
            fs::write(source.join(name), "changed meanwhile").unwrap();
            let shown = click_and_run(&mut app, &fl!("resume")).expect("must restart");
            let expected = fl!(
                "copy-must-restart",
                path = destination.display().to_string(),
                reason = fl!("copy-source-changed")
            );
            assert!(shown.contains(&expected), "{shown}");
            let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
            render_panel(&app, "disconnect-must-restart.png");
            assert_eq!(click_and_run(&mut app, &fl!("discard")), None);
            assert_eq!(
                contents(&target),
                [(destination.with_file_name("other"), b"mine".to_vec())]
            );
        } else {
            // Nothing is asked: asking would need an answer that never comes
            assert_eq!(click_and_run(&mut app, &fl!("resume")), None, "{case:?}");
            let mut expected = vec![(destination.clone(), content.clone())];
            if case == Case::Folder {
                expected.push((target.join("before.txt"), b"before".to_vec()));
                expected.push((target.join("after.txt"), b"after".to_vec()));
                expected.sort();
            }
            assert_eq!(contents(&target), expected, "{case:?}");
            // A large file was continued, not written again
            if let Some(inode) = partial_before {
                assert_eq!(fs::metadata(&destination).unwrap().ino(), inode);
            }
            if case == Case::LargeFile {
                render_panel(&app, "disconnect-resumed.png");
            }
        }
        assert!(app.interrupted_copies.is_empty());
        assert_eq!(interrupted(&state), []);
        assert_eq!(contents(&state), [], "{case:?}");
    }
}

fn copy_of(from: &Path, to: &Path) -> Operation {
    Operation::Copy {
        paths: vec![from.to_path_buf()],
        to: to.to_path_buf(),
        verify: false,
    }
}

#[test]
fn duplicating_a_large_file_again_while_it_is_copied_makes_two_copies() {
    use crate::operation::copy_checkpoint::test_store::Recording;
    use crate::operation::reader::throttle::Throttle;

    let tmp = tempfile::tempdir().unwrap();
    let (folder, state) = (tmp.path().join("folder"), tmp.path().join("state"));
    fs::create_dir(&folder).unwrap();
    let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
    let source = folder.join("big.bin");
    fs::write(&source, &data).unwrap();
    let _recording = Recording::new(&folder, &state);
    let quarter = INTERRUPTED_LEN as u64 / 4;
    let held = Throttle::holding(&source, quarter);

    let first = Controller::default();
    let (first_copy, _) = start(copy_of(&source, &folder), first.clone());
    wait_for_bytes(&first, quarter);
    let second = Controller::default();
    let (second_copy, _) = start(copy_of(&source, &folder), second.clone());
    wait_for_bytes(&second, quarter);

    // Each took a name of its own before copying
    let copies = ["big (Copy 1).bin", "big (Copy 2).bin"].map(|name| folder.join(name));
    for copy in &copies {
        assert_eq!(fs::read(copy).unwrap(), b"", "{copy:?}");
    }
    drop(held);
    first_copy.join().unwrap().unwrap();
    second_copy.join().unwrap().unwrap();

    for copy in &copies {
        assert_eq!(fs::read(copy).unwrap(), data, "{copy:?}");
    }
    assert_eq!(contents(&folder).len(), 3);
    assert_eq!(contents(&state), []);
}

#[test]
fn a_second_copy_to_a_name_being_copied_asks_before_copying() {
    use crate::operation::ReplaceResult;
    use crate::operation::copy_checkpoint::test_store::Recording;
    use crate::operation::reader::throttle::Throttle;

    for answer in [
        ReplaceResult::Replace(false),
        ReplaceResult::KeepBoth(false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let [large, other, target, state] =
            ["large", "other", "target", "state"].map(|name| tmp.path().join(name));
        for dir in [&large, &other, &target] {
            fs::create_dir(dir).unwrap();
        }
        let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
        fs::write(large.join("name.bin"), &data).unwrap();
        fs::write(other.join("name.bin"), "other").unwrap();
        let _recording = Recording::new(&target, &state);
        let quarter = INTERRUPTED_LEN as u64 / 4;
        let held = Throttle::holding(&large, quarter);

        let first = Controller::default();
        let (first_copy, _) = start(copy_of(&large.join("name.bin"), &target), first.clone());
        wait_for_bytes(&first, quarter);
        let second = Controller::default();
        let (second_copy, mut asked) =
            start(copy_of(&other.join("name.bin"), &target), second.clone());

        let message = next_question(&mut asked);
        let Message::DialogPush(DialogPage::Replace { tx, .. }, _) = message else {
            panic!("{message:?}");
        };
        assert_eq!(second.snapshot().bytes_done, 0);
        tx.try_send(answer).unwrap();
        second_copy.join().unwrap().unwrap();
        drop(held);
        let first_result = first_copy.join().unwrap();
        if answer == ReplaceResult::Replace(false) {
            // The first copy lost the name it held, and says so instead of claiming it
            let path = target.join("name.bin").display().to_string();
            let error = first_result.expect_err("the name was taken").to_string();
            assert!(
                error.contains(&fl!("copy-name-lost", path = path)),
                "{error}"
            );
        } else {
            first_result.unwrap();
        }

        let mut expected = if answer == ReplaceResult::KeepBoth(false) {
            vec![
                (target.join("name.bin"), data.clone()),
                (target.join("name (Copy 1).bin"), b"other".to_vec()),
            ]
        } else {
            // The later choice to replace stays
            vec![(target.join("name.bin"), b"other".to_vec())]
        };
        expected.sort();
        assert_eq!(contents(&target), expected, "{answer:?}");
        assert_eq!(contents(&state), [], "{answer:?}");
    }
}

#[test]
fn move_onto_existing_file_renders_the_replace_dialog() {
    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().join("destination");
    fs::create_dir(&to).unwrap();
    let source = tmp.path().join("a");
    fs::write(&source, "new").unwrap();
    fs::write(to.join("a"), "old").unwrap();
    render_move_conflict_and_skip(&source, &to, "move-existing-file-replace-dialog.png");
    assert_eq!(fs::read(source).unwrap(), b"new");
    assert_eq!(fs::read(to.join("a")).unwrap(), b"old");
}

#[test]
fn move_onto_existing_file_can_keep_both() {
    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().join("destination");
    fs::create_dir(&to).unwrap();
    let source = tmp.path().join("a");
    fs::write(&source, "new").unwrap();
    fs::write(to.join("a"), "old").unwrap();
    render_move_conflict_and_answer(
        &source,
        &to,
        "move-existing-file-keep-both.png",
        fl!("keep-both"),
        ReplaceResult::KeepBoth(false),
    );
    assert!(!source.exists());
    assert_eq!(fs::read(to.join("a")).unwrap(), b"old");
    let copy = to.join(format!("a ({} 1)", fl!("copy_noun")));
    assert_eq!(fs::read(copy).unwrap(), b"new");
}

#[test]
fn a_name_that_is_not_utf8_gets_the_replace_dialog() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().join("destination");
    fs::create_dir(&to).unwrap();
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
    let source = tmp.path().join(name);
    fs::write(&source, "new").unwrap();
    fs::write(to.join(name), "old").unwrap();

    render_move_conflict_and_answer(
        &source,
        &to,
        "non-utf8-name-replace-dialog.png",
        fl!("replace"),
        ReplaceResult::Replace(false),
    );
    assert!(!source.exists());
    assert_eq!(fs::read(to.join(name)).unwrap(), b"new");
}

#[test]
fn move_onto_fifo_link_renders_and_skips() {
    use std::os::unix::fs::{FileTypeExt, symlink};

    const CHILD: &str = "ASTROFARER_TEST_FIFO_MOVE_DIALOG";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::extract_tests::move_onto_fifo_link_renders_and_skips",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "FIFO conflict child exited with {status}");
        return;
    }
    // Keep a regression that opens the FIFO from hanging the other tests.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(45));
        eprintln!("the FIFO conflict did not finish without a writer");
        std::process::exit(1);
    });
    let tmp = tempfile::tempdir().unwrap();
    let to = tmp.path().join("destination");
    fs::create_dir(&to).unwrap();
    let source = tmp.path().join("a");
    let fifo = tmp.path().join("fifo");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: c_path is a valid C string in the disposable fixture.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    fs::write(&source, "new").unwrap();
    symlink(&fifo, to.join("a")).unwrap();

    render_move_conflict_and_skip(&source, &to, "move-fifo-link-replace-dialog.png");
    assert_eq!(fs::read(source).unwrap(), b"new");
    assert_eq!(fs::read_link(to.join("a")).unwrap(), fifo);
    assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
}

fn render_move_conflict_and_skip(source: &Path, to: &Path, artifact: &str) {
    render_move_conflict_and_answer(
        source,
        to,
        artifact,
        fl!("skip"),
        ReplaceResult::Skip(false),
    );
}

fn render_move_conflict_and_answer(
    source: &Path,
    to: &Path,
    artifact: &str,
    button: String,
    answer: ReplaceResult,
) {
    use cosmic::iced::futures::StreamExt;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (performed, mut asked) = start(
        Operation::Move {
            paths: vec![source.to_owned()],
            to: to.to_owned(),
            cross_device_copy: false,
            verify: false,
        },
        Controller::default(),
    );
    let message = next_question(&mut asked);
    let Message::DialogPush(DialogPage::Replace { conflict_count, .. }, _) = &message else {
        panic!("{message:?}");
    };
    assert_eq!(*conflict_count, 1);
    let mut app = app_in(to);
    let _ = app.update(message);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(800.0, 600.0),
        app.dialog().expect("a replace dialog"),
    );
    let name = source.file_name().unwrap().to_string_lossy();
    for text in [
        fl!("replace-title", filename = name.as_ref()),
        fl!("original-file"),
        fl!("replace-with"),
        fl!("replace"),
        fl!("skip"),
        fl!("keep-both"),
        fl!("cancel"),
    ] {
        ui.find(text)
            .expect("the dialog shows the conflict and its actions");
    }
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the replace dialog")
            .matches_image(PathBuf::from(dir).join(artifact))
            .expect("save the rendered dialog");
    }
    let at = ui.find(button).unwrap().bounds().center();
    ui.point_at(at);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
    let _ = ui.simulate(iced_test::simulator::click());
    let chosen = ui
        .into_messages()
        .next()
        .expect("the button should send a message");
    assert!(matches!(chosen, Message::ReplaceResult(result) if result == answer));
    let mut actions = cosmic::iced::runtime::task::into_stream(app.update(chosen)).unwrap();
    runtime.block_on(actions.next());
    performed.join().unwrap().unwrap();
}

/// The next thing an operation asks.
fn next_question(asked: &mut mpsc::Receiver<Message>) -> Message {
    let start = std::time::Instant::now();
    loop {
        if let Ok(message) = asked.try_recv() {
            return message;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "nothing asked");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn menu_offers_extract(app: &App, render: Option<&str>) -> bool {
    menu_offers(app, Action::ExtractHere, render)
}

/// Whether the context menu of the selection has an entry for `action`. The tab is
/// right-clicked below its items. Menu labels cannot be searched for, so each height is
/// then clicked in turn.
fn menu_offers(app: &App, action: Action, render: Option<&str>) -> bool {
    let tab = app.tab_model.active_data::<Tab>().unwrap();
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let moved = |position| Event::Mouse(MouseEvent::CursorMoved { position });
    let anchor = Point::new(200.0, 150.0);
    let mut render = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR"));
    (0u8..40).any(|step| {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(800.0, 900.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        ui.point_at(anchor);
        let _ = ui.simulate([
            Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
            Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
        ]);
        let _ = ui.simulate([moved(anchor)]);
        if let Some((name, artifacts)) = render.take() {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the context menu")
                .matches_image(PathBuf::from(artifacts).join(name))
                .expect("write the context menu render");
        }
        let entry = Point::new(anchor.x + 40.0, anchor.y + 18.0 + 18.0 * f32::from(step));
        ui.point_at(entry);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().any(
            |message| matches!(message, tab::Message::ContextAction(clicked) if clicked == action),
        )
    })
}

/// Runs the queued operations from `first` on and returns the tasks from their results.
fn run_queued(app: &mut App, first: u64) -> Task<Message> {
    let compio = compio::runtime::Runtime::new().unwrap();
    let (mut completed, mut errors) = (Vec::new(), Vec::new());
    for (id, (operation, controller)) in app.pending_operations.clone() {
        if id < first {
            continue;
        }
        let (tx, _rx) = mpsc::channel(1);
        let tx = Arc::new(tokio::sync::Mutex::new(tx));
        match compio.block_on(operation.perform(&tx, controller)) {
            Ok(selection) => completed.push((id, selection)),
            Err(err) => errors.push((id, err)),
        }
    }
    app.update(Message::PendingResults(completed, errors))
}

/// Selects exactly `names` among the items of the active tab.
fn select_all(app: &mut App, dir: &Path, names: &[&str]) {
    select(app, dir, "");
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = names.contains(&&*item.name);
    }
}

/// The lines of the results dialog in front, which is drawn and saved to
/// `KTASK_ARTIFACT_DIR` as `render` when set, and then closed.
fn close_results(app: &mut App, render: Option<&str>) -> Vec<String> {
    let Some(DialogPage::TestResults(ids)) = app.dialog_pages.front() else {
        panic!("no results dialog: {:?}", app.dialog_pages.front());
    };
    let mut lines: Vec<_> = ids
        .iter()
        .map(|id| {
            let text = app.archive_tests[id].text();
            text.replace(['\u{2068}', '\u{2069}'], "")
        })
        .collect();
    lines.sort();
    if let Some((name, artifacts)) = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR")) {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(640.0, 520.0),
            Application::dialog(app).expect("the results are shown"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join(name))
        .expect("write the dialog render");
    }
    let _ = app.update(Message::DialogCancel);
    assert!(app.dialog_pages.front().is_none(), "one dialog for all");
    lines
}

#[test]
fn testing_from_the_menu_gives_each_selection_a_verdict_and_creates_nothing() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("good.zip"), ZIP).unwrap();
    fs::write(dir.join("download.bin"), TGZ).unwrap();
    fs::write(dir.join("cut.tgz"), &TGZ[..TGZ.len() - 4]).unwrap();
    fs::write(dir.join("old.tar"), [0; 1024]).unwrap();
    fs::write(dir.join("notes.txt"), "just text").unwrap();
    let mut app = app_in(dir);
    for (names, offered) in [
        (&["good.zip"][..], true),
        (&["download.bin"], true),
        (&["cut.tgz"], true),
        (&["old.tar"], false),
        (&["notes.txt"], false),
        (&["good.zip", "notes.txt"], false),
        (&["good.zip", "old.tar"], true),
    ] {
        select_all(&mut app, dir, names);
        let render = (names == ["good.zip"]).then_some("test-archive-menu.png");
        assert_eq!(
            menu_offers(&app, Action::VerifyArchive, render),
            offered,
            "{names:?}"
        );
    }

    select_all(
        &mut app,
        dir,
        &["good.zip", "download.bin", "cut.tgz", "old.tar"],
    );
    let first = app.pending_operation_id;
    let _queued = app.update(Action::VerifyArchive.message(None));
    assert_eq!(app.pending_operations.len(), 4);
    let _ = run_queued(&mut app, first);

    assert!(app.pending_operations.is_empty());
    assert_eq!(
        close_results(&mut app, Some("test-archive-results.png")),
        [
            "Failed: \"cut.tgz\"\n\
                 \"cut.tgz\" is damaged or is not a gzip-compressed TAR archive.",
            "Incomplete: \"old.tar\"\n\
                 \"old.tar\" is in a format that cannot be tested.",
            "Passed: \"download.bin\"",
            "Passed: \"good.zip\"",
        ]
    );
    assert_eq!(fs::read_dir(dir).unwrap().count(), 5);
}

#[test]
fn testing_rar_archives_reports_what_libarchive_cannot_check() {
    assert!(
        crate::libarchive::available(),
        "libarchive.so.13 is needed to read RAR archives"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Made by WinRAR; see samples/archive/README.md
    let mut damaged = include_bytes!("../../samples/archive/fixture-rar4-compressed.rar").to_vec();
    damaged[9_000] ^= 0x10;
    for (name, bytes) in [
        (
            "compressed.rar",
            &include_bytes!("../../samples/archive/fixture-rar5.rar")[..],
        ),
        (
            "stored.rar",
            include_bytes!("../../samples/archive/fixture.rar"),
        ),
        (
            "encrypted.rar",
            include_bytes!("../../samples/archive/fixture-rar5-encrypted.rar"),
        ),
        ("damaged.rar", &damaged),
    ] {
        fs::write(dir.join(name), bytes).unwrap();
    }
    let mut app = app_in(dir);
    select_all(&mut app, dir, &["compressed.rar"]);
    assert!(menu_offers(&app, Action::ExtractHere, None));
    assert!(menu_offers(&app, Action::VerifyArchive, None));

    select_all(
        &mut app,
        dir,
        &[
            "compressed.rar",
            "stored.rar",
            "encrypted.rar",
            "damaged.rar",
        ],
    );
    let first = app.pending_operation_id;
    let _queued = app.update(Action::VerifyArchive.message(None));
    assert_eq!(app.pending_operations.len(), 4);
    let _ = run_queued(&mut app, first);

    assert_eq!(
        close_results(&mut app, Some("test-rar-results.png")),
        [
            "Failed: \"damaged.rar\"\n\
                 \"damaged.rar\" is damaged or is not a valid RAR archive.",
            "Incomplete: \"encrypted.rar\"\n\
                 2 files in \"encrypted.rar\" are encrypted and cannot be checked. \
                 No damage was found in what could be checked.",
            "Incomplete: \"stored.rar\"\n\
                 Some files in \"stored.rar\" are stored without compression or carry no \
                 checksum, so they cannot be checked. No damage was found in what could be \
                 checked.",
            "Passed: \"compressed.rar\"",
        ]
    );
    assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
}

#[test]
fn a_cancelled_test_is_incomplete_even_if_its_work_was_done() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("a.zip"), ZIP).unwrap();
    fs::write(dir.join("b.zip"), ZIP).unwrap();
    let mut app = app_in(dir);
    select_all(&mut app, dir, &["a.zip", "b.zip"]);
    let cancelled = [
        "Incomplete: \"a.zip\"\nThe test was cancelled.",
        "Incomplete: \"b.zip\"\nThe test was cancelled.",
    ];

    // Cancelled before the work starts
    let first = app.pending_operation_id;
    let _queued = app.update(Message::VerifyArchive(None));
    let _ = app.update(Message::PendingCancelAll);
    let _ = run_queued(&mut app, first);
    assert_eq!(close_results(&mut app, None), cancelled);

    // Cancelled after the work succeeded, before the result arrived
    let first = app.pending_operation_id;
    let _queued = app.update(Message::VerifyArchive(None));
    let compio = compio::runtime::Runtime::new().unwrap();
    let mut completed = Vec::new();
    for (id, (operation, controller)) in app.pending_operations.clone() {
        let (tx, _rx) = mpsc::channel(1);
        let tx = Arc::new(tokio::sync::Mutex::new(tx));
        let selection = compio.block_on(operation.perform(&tx, controller));
        completed.push((id, selection.expect("the archive is intact")));
    }
    let _ = app.update(Message::PendingCancel(first));
    let _ = app.update(Message::PendingCancel(first + 1));
    let _ = app.update(Message::PendingResults(completed, Vec::new()));
    assert_eq!(close_results(&mut app, None), cancelled);

    // Running again after that gives a fresh verdict
    let first = app.pending_operation_id;
    let _queued = app.update(Message::VerifyArchive(None));
    let _ = run_queued(&mut app, first);
    assert_eq!(
        close_results(&mut app, None),
        ["Passed: \"a.zip\"", "Passed: \"b.zip\""]
    );
}

const PANEL: Size = Size::new(480.0, 640.0);

/// Where the operations panel shows `text`.
fn panel_text(app: &App, text: &str) -> cosmic::iced::Rectangle {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.edit_history(),
    );
    let found = ui.find(text.to_owned());
    found
        .unwrap_or_else(|err| panic!("{text:?} is not in the panel: {err}"))
        .bounds()
}

/// What clicking `from_right` of the panel's right edge sends, at the first height below the
/// title of the job `id` where that sends anything. `None` if nothing does before `end`.
fn click_below_title(app: &App, id: u64, from_right: f32, end: f32) -> Option<Message> {
    let (title, _) = app.pending_operations[&id].0.job().unwrap();
    let mut y = panel_text(app, &title).y;
    while y < end {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        );
        let point = Point::new(PANEL.width - from_right, y);
        ui.point_at(point);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
        let _ = ui.simulate(iced_test::simulator::click());
        if let Some(message) = ui.into_messages().next() {
            return Some(message);
        }
        y += 4.0;
    }
    None
}

fn render_panel(app: &App, name: &str) {
    let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") else {
        return;
    };
    let path = PathBuf::from(artifacts).join(name);
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.edit_history(),
    )
    .snapshot(&cosmic::Theme::dark())
    .expect("render the panel")
    .matches_image(path)
    .expect("write the panel render");
}

/// Waits until the job has done `bytes` of its work.
fn wait_for_bytes(controller: &Controller, bytes: u64) {
    let start = std::time::Instant::now();
    while controller.snapshot().bytes_done < bytes {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "did not reach {bytes}: {:?} {:?}",
            controller.state(),
            controller.snapshot()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Asserts that the footer says `text`, and renders it to the artifact `name`.
fn footer_shows(app: &App, text: &str, name: &str) {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.footer().expect("a footer"),
    );
    ui.find(text.to_owned())
        .unwrap_or_else(|err| panic!("{text:?} is not in the footer: {err}"));
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the footer")
            .matches_image(PathBuf::from(artifacts).join(name))
            .expect("write the footer render");
    }
}

#[test]
fn a_throttled_copy_holds_still_while_paused_and_ends_with_the_same_bytes() {
    use crate::clipboard::{ClipboardKind, ClipboardPaste};
    use crate::operation::ControllerStatus;
    use crate::operation::reader::throttle::Throttle;
    use std::sync::atomic::Ordering;

    // Copied in 32 pieces of 128 KiB
    const LEN: usize = 4 * 1024 * 1024;
    const DELAY: Duration = Duration::from_millis(25);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
    let wait_until = |what: &str, reached: &dyn Fn() -> bool| {
        let start = std::time::Instant::now();
        while !reached() {
            assert!(start.elapsed() < Duration::from_secs(30), "never {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    for cancel_while_paused in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (source, target) = (dir.join("source"), dir.join("target"));
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("video.bin"), &data).unwrap();
        let copied = target.join("video.bin");

        let throttle = Throttle::new(&source, DELAY);
        throttle.hold_at(LEN as u64 / 4);
        let pieces = throttle.checkpoints();

        let mut app = app_in(dir);
        let id = app.pending_operation_id;
        // The unrun task owns the primary controller: dropping it would cancel the job
        let _task = app.update(Message::PasteContents(
            target.clone(),
            ClipboardPaste {
                kind: ClipboardKind::Copy,
                paths: vec![source.join("video.bin")],
            },
        ));
        let (operation, controller) = app.pending_operations[&id].clone();
        let job = controller.clone();

        // The operation thread, which the test can keep busy as another job would
        let (busy_tx, busy_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            compio::runtime::Runtime::new().unwrap().block_on(async {
                let copy = async {
                    let (tx, _rx) = mpsc::channel(1);
                    let tx = Arc::new(tokio::sync::Mutex::new(tx));
                    done_tx.send(operation.perform(&tx, job).await).unwrap();
                };
                let busy = async {
                    if let Ok((entered, release)) = busy_rx.await {
                        let entered: std::sync::mpsc::Sender<()> = entered;
                        let release: std::sync::mpsc::Receiver<()> = release;
                        entered.send(()).unwrap();
                        _ = release.recv();
                    }
                };
                cosmic::iced::futures::future::join(copy, busy).await;
            });
        });
        let phase = |app: &App| {
            let (operation, controller) = &app.pending_operations[&id];
            let (_, activity) = operation.job().unwrap();
            Phase::of(&controller.snapshot(), controller.status())
                .text(&activity, controller.progress())
        };
        // The first word of the phase line, without the marks around a placeholder
        let word = |app: &App| {
            let phase = phase(app).replace(['\u{2068}', '\u{2069}'], "");
            phase.split(' ').next().unwrap_or_default().to_owned()
        };
        let click = |app: &App, from_right| {
            click_below_title(app, id, from_right, PANEL.height).expect("a button")
        };

        // Held in the middle of its ninth piece, where it cannot act on a pause yet
        wait_until("a quarter done", &|| pieces.load(Ordering::SeqCst) == 9);
        let _ = app.update(Message::ProgressTick);
        let pause = click(&app, 72.0);
        assert!(matches!(pause, Message::PendingPause(_, true)));
        let _ = app.update(pause);
        assert_eq!(controller.status(), ControllerStatus::Pausing);
        assert_eq!(word(&app), "Pausing");
        panel_text(&app, &phase(&app));
        footer_shows(&app, &fl!("progress-state-pausing"), "footer-pausing.png");
        render_panel(&app, "copy-pausing.png");
        assert!(app.progress_is_changing());

        // It finishes the piece it is on, and waits
        throttle.hold_at(u64::MAX);
        wait_until("paused", &|| {
            controller.status() == ControllerStatus::Paused
        });
        let _ = app.update(Message::ProgressTick);
        assert!(!app.progress_is_changing());
        let progress = || {
            (
                controller.snapshot(),
                controller.progress(),
                fs::metadata(&copied).unwrap().len(),
                pieces.load(Ordering::SeqCst),
            )
        };
        let paused_at = progress();
        assert_eq!(paused_at.0.bytes_done, 9 * 128 * 1024);
        assert_eq!(paused_at.2, paused_at.0.bytes_done);
        // Long enough for the rest of the copy, had it gone on
        std::thread::sleep(DELAY * 40);
        assert_eq!(progress(), paused_at, "the copy advanced while paused");
        assert!(done.try_recv().is_err());
        assert_eq!(word(&app), "Paused");
        panel_text(&app, &phase(&app));
        footer_shows(&app, &fl!("progress-state-paused"), "footer-paused.png");
        render_panel(&app, "copy-paused.png");

        if cancel_while_paused {
            drop(busy_tx);
            let cancel = click(&app, 36.0);
            let _ = app.update(cancel);
            let result = done.recv_timeout(Duration::from_secs(30)).unwrap();
            let _ = app.update(Message::PendingError(id, result.unwrap_err()));
            assert!(!copied.exists(), "the partial copy is removed");
        } else {
            let (entered_tx, entered) = std::sync::mpsc::channel();
            let (release, release_rx) = std::sync::mpsc::channel();
            busy_tx.send((entered_tx, release_rx)).unwrap();
            entered.recv_timeout(Duration::from_secs(30)).unwrap();

            let resume = click(&app, 72.0);
            assert!(matches!(resume, Message::PendingPause(_, false)));
            let _ = app.update(resume);
            assert_eq!(controller.status(), ControllerStatus::Resuming);
            assert_eq!(word(&app), "Resuming");
            panel_text(&app, &phase(&app));
            footer_shows(&app, &fl!("progress-state-resuming"), "footer-resuming.png");
            render_panel(&app, "copy-resuming.png");
            assert!(app.progress_is_changing());
            assert_eq!(progress(), paused_at);

            release.send(()).unwrap();
            let result = done.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(controller.snapshot().bytes_done, LEN as u64);
            // Went on from where it was: no piece was copied twice
            assert_eq!(pieces.load(Ordering::SeqCst), 32);
            let _ = app.update(Message::PendingComplete(id, result.unwrap()));
            assert_eq!(fs::read(&copied).unwrap(), data);
        }
        worker.join().unwrap();
        assert!(app.pending_operations.is_empty());
        assert_eq!(fs::read(source.join("video.bin")).unwrap(), data);
    }
}

#[test]
fn a_running_archive_test_and_a_copy_are_told_apart_and_cancelled_alone() {
    use crate::clipboard::{ClipboardKind, ClipboardPaste};
    use crate::operation::reader::throttle::Throttle;

    const LEN: usize = 4 * 1024 * 1024;
    let plain = |text: &str| text.replace(['\u{2068}', '\u{2069}'], "");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();

    for cancel_the_test in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (source, target) = (dir.join("source"), dir.join("target"));
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("video.bin"), &data).unwrap();
        let mut writer = zip::ZipWriter::new(fs::File::create(dir.join("a.zip")).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("data", stored).unwrap();
        writer.write_all(&data).unwrap();
        writer.finish().unwrap();

        // Both stay at work, a quarter done, until the test lets them go on
        let quarter = LEN as u64 / 4;
        let held_test = Throttle::holding(&dir.join("a.zip"), quarter);
        let held_copy = Throttle::holding(&source, quarter);

        let mut app = app_in(dir);
        select(&mut app, dir, "a.zip");
        let test = app.pending_operation_id;
        // The unrun tasks own the primary controllers: dropping them would cancel the jobs
        let _test = app.update(Message::VerifyArchive(None));
        let copy = app.pending_operation_id;
        let _copy = app.update(Message::PasteContents(
            target.clone(),
            ClipboardPaste {
                kind: ClipboardKind::Copy,
                paths: vec![source.join("video.bin")],
            },
        ));

        // Both run on one operation thread, as in the application
        let jobs = app.pending_operations.clone();
        let (done_tx, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            compio::runtime::Runtime::new().unwrap().block_on(async {
                cosmic::iced::futures::future::join_all(jobs.into_iter().map(
                    |(id, (operation, controller))| {
                        let done_tx = done_tx.clone();
                        async move {
                            let (tx, _rx) = mpsc::channel(1);
                            let tx = Arc::new(tokio::sync::Mutex::new(tx));
                            let result = operation.perform(&tx, controller).await;
                            done_tx.send((id, result)).unwrap();
                        }
                    },
                ))
                .await;
            });
        });
        let controller = |app: &App, id| app.pending_operations[&id].1.clone();
        wait_for_bytes(&controller(&app, test), quarter);
        wait_for_bytes(&controller(&app, copy), quarter);
        let _ = app.update(Message::ProgressTick);

        // Each row names its job and item, and says what it is doing
        let title = |app: &App, id| app.pending_operations[&id].0.job().unwrap().0;
        assert_eq!(plain(&title(&app, test)), "Test archive \"a.zip\"");
        assert_eq!(
            plain(&title(&app, copy)),
            "Copy \"video.bin\" to \"target\""
        );
        let phase = |app: &App, id| {
            let (operation, controller) = &app.pending_operations[&id];
            let (_, activity) = operation.job().unwrap();
            Phase::of(&controller.snapshot(), controller.status())
                .text(&activity, controller.progress())
        };
        assert!(plain(&phase(&app, test)).starts_with("Testing ("));
        assert!(plain(&phase(&app, copy)).starts_with("Copying ("));
        // The newer job is listed first
        let test_top = panel_text(&app, &title(&app, test)).y;
        assert!(panel_text(&app, &title(&app, copy)).y < test_top);
        render_panel(
            &app,
            &format!("jobs-running-{}.png", u8::from(cancel_the_test)),
        );

        // Each row has its own pause and cancel buttons
        let (cancelled, kept) = if cancel_the_test {
            (test, copy)
        } else {
            (copy, test)
        };
        for id in [test, copy] {
            let end = PANEL.height;
            assert!(matches!(
                click_below_title(&app, id, 36.0, end),
                Some(Message::PendingCancel(sent)) if sent == id
            ));
            assert!(matches!(
                click_below_title(&app, id, 72.0, end),
                Some(Message::PendingPause(sent, true)) if sent == id
            ));
        }

        let click = click_below_title(&app, cancelled, 36.0, PANEL.height).unwrap();
        let _ = app.update(click);
        assert!(controller(&app, cancelled).is_cancelled());
        assert_eq!(
            controller(&app, kept).state(),
            crate::operation::ControllerState::Running
        );
        // Until it has stopped, the cancelled row says so and offers nothing
        assert_eq!(phase(&app, cancelled), fl!("job-cancelling"));
        panel_text(&app, &fl!("job-cancelling"));
        // The copy is listed above the test
        let end = if cancelled == copy {
            panel_text(&app, &title(&app, test)).y
        } else {
            PANEL.height
        };
        for from_right in [36.0, 72.0] {
            assert!(click_below_title(&app, cancelled, from_right, end).is_none());
        }
        render_panel(
            &app,
            &format!("jobs-cancelling-{}.png", u8::from(cancel_the_test)),
        );

        let (id, result) = done.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(id, cancelled);
        let _ = app.update(Message::PendingError(id, result.unwrap_err()));
        assert_eq!(
            app.pending_operations.keys().copied().collect::<Vec<_>>(),
            [kept]
        );
        // A cancelled test is reported at once; a cancelled copy needs no dialog
        if cancel_the_test {
            assert_eq!(
                close_results(&mut app, None),
                ["Incomplete: \"a.zip\"\nThe test was cancelled."]
            );
        } else {
            assert!(app.dialog_pages.front().is_none());
        }

        // The other one goes on, and can still be paused and resumed
        held_test.hold_at(2 * quarter);
        held_copy.hold_at(2 * quarter);
        wait_for_bytes(&controller(&app, kept), 2 * quarter);
        let pause = click_below_title(&app, kept, 72.0, PANEL.height).unwrap();
        let _ = app.update(pause);
        // Pausing until the held job gets to where it can wait
        let word = plain(&phase(&app, kept));
        let word = word.split(' ').next();
        assert!(matches!(word, Some("Pausing" | "Paused")), "{word:?}");
        render_panel(
            &app,
            &format!("jobs-paused-{}.png", u8::from(cancel_the_test)),
        );
        let resume = click_below_title(&app, kept, 72.0, PANEL.height).unwrap();
        assert!(matches!(resume, Message::PendingPause(_, false)));
        let _ = app.update(resume);

        drop((held_test, held_copy));
        let (id, result) = done.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(id, kept);
        let _ = app.update(Message::PendingComplete(id, result.unwrap()));
        worker.join().unwrap();
        assert!(app.pending_operations.is_empty());

        assert_eq!(fs::read(source.join("video.bin")).unwrap(), data);
        let copied = fs::read(target.join("video.bin"));
        if cancel_the_test {
            assert_eq!(copied.unwrap(), data);
            assert!(app.dialog_pages.front().is_none());
        } else {
            assert!(copied.is_err(), "the partial copy is removed");
            assert_eq!(close_results(&mut app, None), ["Passed: \"a.zip\""]);
        }
    }
}

/// Types `typed` into the password prompt in front and presses Enter, then runs the test
/// this queued and returns the tasks from its result. When set, `render` saves the
/// prompt as it looks before Enter to `KTASK_ARTIFACT_DIR`.
fn answer_password(app: &mut App, typed: &str, render: Option<&str>) -> Task<Message> {
    let field = app.dialog_text_input.clone();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(640.0, 520.0),
        Application::dialog(app).expect("the password prompt is shown"),
    );
    ui.click(field).expect("the password field");
    let _ = ui.typewrite(typed);
    if let Some((name, artifacts)) = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR")) {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the prompt")
            .matches_image(PathBuf::from(artifacts).join(name))
            .expect("write the prompt render");
    }
    let _ = ui.tap_key(iced_test::core::keyboard::key::Named::Enter);
    let messages: Vec<_> = ui.into_messages().collect();
    // Neither the messages carrying the password nor the queued test show it
    let shown = format!("{messages:?}");
    assert!(typed.is_empty() || !shown.contains(typed), "{shown}");
    let first = app.pending_operation_id;
    // The unrun tasks own the primary controllers: dropping them would cancel the test
    let _queued: Vec<_> = messages.into_iter().map(|m| app.update(m)).collect();
    assert_eq!(app.pending_operations.len(), 1, "{shown}");
    let queued = format!("{:?}", app.pending_operations);
    assert!(typed.is_empty() || !queued.contains(typed), "{queued}");
    run_queued(app, first)
}

#[test]
fn verifying_an_encrypted_zip_asks_for_the_password_and_runs_again() {
    const RIGHT: &str = "right-pw-7c1e";
    const WRONG: &str = "wrong-pw-93bd";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    encrypted_zip(&dir.join("a.zip"), RIGHT);
    let mut app = app_in(dir);
    select(&mut app, dir, "a.zip");

    let first = app.pending_operation_id;
    let _queued = app.update(Message::VerifyArchive(None));
    let _ = run_queued(&mut app, first);

    // No password and a wrong one bring back an empty prompt, without a verdict
    for (typed, render) in [("", None), (WRONG, Some("test-password-typed.png"))] {
        let _ = answer_password(&mut app, typed, render);
        let Some(DialogPage::ExtractPassword { password, .. }) = app.dialog_pages.front() else {
            panic!("no password dialog: {:?}", app.dialog_pages.front());
        };
        assert!(password.0.is_empty());
        assert_eq!(app.dialog_pages.pages.len(), 1);
        assert!(app.archive_tests.is_empty());
        for (_, _, error) in app.failed_operations.values() {
            assert_eq!(error, "Password required");
        }
        let failed = format!("{:?}", app.failed_operations);
        assert!(!failed.contains(WRONG), "{failed}");
    }

    let _ = answer_password(&mut app, RIGHT, None);
    assert_eq!(close_results(&mut app, None), ["Passed: \"a.zip\""]);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);

    // Closing the password dialog, by button or Escape, leaves the test incomplete
    for escape in [false, true] {
        let first = app.pending_operation_id;
        let _queued = app.update(Message::VerifyArchive(None));
        let _ = run_queued(&mut app, first);
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::ExtractPassword { .. })
        ));
        if escape {
            let _ = Application::on_escape(&mut app);
        } else {
            let _ = app.update(Message::DialogCancel);
        }
        assert_eq!(
            close_results(&mut app, None),
            ["Incomplete: \"a.zip\"\nNo password was given."]
        );
    }
}

/// Checks the rendered password question against the archive that needs it.
fn check_password_prompt(app: &App, path: &Path) {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(640.0, 520.0),
        Application::dialog(app).expect("the password prompt is shown"),
    );
    ui.find(fl!(
        "extract-password-archive",
        name = path.to_string_lossy()
    ))
    .expect("the prompt names the archive and its location");
}

/// Creates a small encrypted ZIP for password retry tests.
fn encrypted_zip(path: &Path, password: &str) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .with_aes_encryption(zip::AesMode::Aes256, password);
    writer.start_file("secret", options).unwrap();
    writer.write_all(b"secret").unwrap();
    writer.finish().unwrap();
}

#[test]
fn extraction_password_resumes_only_the_unfinished_archives() {
    use std::os::unix::fs::MetadataExt;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    for (third, cancel) in [(false, false), (true, false), (true, true)] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.zip"), ZIP).unwrap();
        encrypted_zip(&dir.join("b.zip"), "secret-password");
        if third {
            fs::write(dir.join("c.zip"), ZIP).unwrap();
        }
        let mut app = app_in(dir);
        select_all(&mut app, dir, &["a.zip", "b.zip", "c.zip"]);
        let first = app.pending_operation_id;
        let _queued = app.update(Message::ExtractHere(None));
        let _ = run_queued(&mut app, first);

        check_password_prompt(&app, &dir.join("b.zip"));
        let before = fs::metadata(dir.join("a")).unwrap();
        let original = contents(&dir.join("a"));
        let initial_count = fs::read_dir(dir).unwrap().count();
        assert_eq!(initial_count, if third { 4 } else { 3 });
        let _ = answer_password(
            &mut app,
            "wrong-password",
            (third && !cancel).then_some("extract-password-retry.png"),
        );
        check_password_prompt(&app, &dir.join("b.zip"));
        assert_eq!(fs::read_dir(dir).unwrap().count(), initial_count);

        if cancel {
            let _ = app.update(Message::DialogCancel);
            assert_eq!(fs::read_dir(dir).unwrap().count(), initial_count);
        } else {
            let id = app.pending_operation_id;
            let completion = answer_password(&mut app, "secret-password", None);
            let mut actions = cosmic::iced::runtime::task::into_stream(completion).unwrap();
            use cosmic::iced::futures::StreamExt;
            let scan = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while let Some(action) = actions.next().await {
                        if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                            message @ Message::TabRescan(..),
                        )) = action
                        {
                            return message;
                        }
                    }
                    panic!("successful extraction did not rescan the folder");
                })
                .await
                .expect("successful extraction did not rescan the folder")
            });
            let _ = app.update(scan);
            let mut selected: Vec<_> = app.selected_paths(None).collect();
            selected.sort();
            let expected = if third {
                vec![dir.join("a"), dir.join("b"), dir.join("c")]
            } else {
                vec![dir.join("a"), dir.join("b")]
            };
            assert_eq!(selected, expected);

            let operation = &app.complete_operations[&id];
            let text = operation.completed_text();
            let plain_text = text.replace(['\u{2068}', '\u{2069}'], "");
            assert!(
                plain_text.starts_with(&format!("Extracted {} items", expected.len())),
                "{plain_text}"
            );
            assert_eq!(operation.toast().as_deref(), Some(text.as_str()));
            assert!(panel_shows(&app, &text), "{text}");
            assert_eq!(fs::read(dir.join("b/secret")).unwrap(), b"secret");
            if third {
                let expected: Vec<_> = original
                    .iter()
                    .map(|(path, bytes)| {
                        (
                            dir.join("c")
                                .join(path.strip_prefix(dir.join("a")).unwrap()),
                            bytes.clone(),
                        )
                    })
                    .collect();
                assert_eq!(contents(&dir.join("c")), expected);
            }
            assert_eq!(
                fs::read_dir(dir).unwrap().count(),
                if third { 6 } else { 4 }
            );
        }

        assert!(app.dialog_pages.front().is_none());
        assert_eq!(contents(&dir.join("a")), original);
        let after = fs::metadata(dir.join("a")).unwrap();
        assert_eq!(
            (before.ino(), before.ctime(), before.ctime_nsec()),
            (after.ino(), after.ctime(), after.ctime_nsec())
        );
    }
}

#[test]
fn password_prompts_for_same_named_archives_identify_each_location() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut app = app_in(dir);
    let first = app.pending_operation_id;
    let mut queued = Vec::new();
    let paths: Vec<_> = ["first", "second"]
        .iter()
        .map(|folder| {
            let parent = dir.join(folder);
            fs::create_dir(&parent).unwrap();
            let path = parent.join("same.zip");
            encrypted_zip(&path, "secret-password");
            queued.push(app.operation(Operation::Verify {
                path: path.clone(),
                password: None,
            }));
            path
        })
        .collect();
    let _ = run_queued(&mut app, first);
    check_password_prompt(&app, &paths[0]);
    let _ = app.update(Message::DialogCancel);
    check_password_prompt(&app, &paths[1]);
    let _ = answer_password(
        &mut app,
        "secret-password",
        Some("test-password-location.png"),
    );
    assert_eq!(
        close_results(&mut app, None),
        [
            "Incomplete: \"same.zip\"\nNo password was given.",
            "Passed: \"same.zip\""
        ]
    );
}

/// Extracts the selection here and runs the queued operation, handing an error to the app.
fn extract_here(app: &mut App) -> Result<(), u64> {
    let id = app.pending_operation_id;
    // The unrun task owns the primary controller: dropping it would cancel the operation
    let _queued = app.update(Message::ExtractHere(None));
    let (operation, controller) = app.pending_operations[&id].clone();
    let (tx, _rx) = mpsc::channel(1);
    let result = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller));
    result.map(drop).map_err(|err| {
        let _ = app.update(Message::PendingError(id, err));
        id
    })
}

#[test]
fn fixtures_extract_whatever_their_name_says() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();

    for (kind, bytes) in [("zip", ZIP), ("tgz", TGZ)] {
        // Name of the file and of the folder it extracts to
        for (name, folder) in [
            ("download", "download (Copy 1)"),
            ("download.bin", "download"),
            ("report.pdf", "report"),
            ("notes.txt", "notes"),
            ("photos.zip", "photos"),
            ("photos.tar.gz", "photos"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            fs::write(dir.join(name), bytes).unwrap();
            let mut app = app_in(dir);
            select(&mut app, dir, name);

            let render = (name == "report.pdf").then(|| format!("extract-menu-{kind}.png"));
            assert!(
                menu_offers_extract(&app, render.as_deref()),
                "{kind} as {name}"
            );
            assert_eq!(extract_here(&mut app), Ok(()), "{kind} as {name}");
            let out = dir.join(folder);
            assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello\n");
            assert_eq!(
                fs::read(out.join("nested/data.txt")).unwrap(),
                b"nested data\n"
            );
            assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
        }
    }
}

// Search results and Recents can select archives that are in different folders
#[test]
fn archives_from_several_folders_extract_next_to_themselves() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut items = Vec::new();
    for (folder, name, bytes) in [
        ("broken", "bad.zip", &b"not an archive"[..]),
        ("left", "one.zip", ZIP),
        ("right", "two.tar.gz", TGZ),
    ] {
        let folder = dir.join(folder);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(name), bytes).unwrap();
        items.extend(Location::Path(folder).scan(IconSizes::default()).1);
    }
    let mut app = app_in(dir);
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    tab.set_items(items);
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = true;
    }

    let _queued = app.update(Message::ExtractHere(None));
    let compio = compio::runtime::Runtime::new().unwrap();
    let (mut completed, mut errors) = (Vec::new(), Vec::new());
    for (id, (operation, controller)) in app.pending_operations.clone() {
        let (tx, _rx) = mpsc::channel(1);
        let tx = Arc::new(tokio::sync::Mutex::new(tx));
        match compio.block_on(operation.perform(&tx, controller)) {
            Ok(selection) => completed.push((id, selection)),
            Err(err) => errors.push((id, err)),
        }
    }

    let mut selected: Vec<_> = completed
        .iter()
        .flat_map(|(_, selection)| selection.selected.clone())
        .collect();
    selected.sort();
    assert_eq!(selected, [dir.join("left/one"), dir.join("right/two")]);
    for out in selected {
        assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello\n");
        assert_eq!(
            fs::read(out.join("nested/data.txt")).unwrap(),
            b"nested data\n"
        );
    }
    // A bad archive in one folder does not keep the others from being extracted
    let failed: Vec<_> = errors.iter().map(|(id, _)| *id).collect();
    let _ = app.update(Message::PendingResults(completed, errors));
    assert!(app.pending_operations.is_empty());
    let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
        panic!("no failure dialog");
    };
    assert_eq!(ids, &failed);
    assert_eq!(fs::read_dir(dir.join("broken")).unwrap().count(), 1);
}

// Opening a file chooses the application by its reported type. For a generic name the MIME
// database reads the content.
#[test]
fn generically_named_archives_are_reported_as_archives() {
    let tmp = tempfile::tempdir().unwrap();
    for (bytes, mime) in [(ZIP, "application/zip"), (TGZ, "application/gzip")] {
        for name in ["download", "download.bin", "download.dat"] {
            let path = tmp.path().join(name);
            fs::write(&path, bytes).unwrap();
            assert_eq!(mime_icon::mime_for_path(&path, None, false), mime, "{name}");
        }
    }
}

#[test]
fn documents_and_plain_files_are_not_offered_for_extraction() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Documents built on ZIP are not archives to the user: OpenDocument names its type in
    // a first entry, and Word documents are known to the MIME database as ZIP
    let mut odt = zip::ZipWriter::new(fs::File::create(dir.join("letter.odt")).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    odt.start_file("mimetype", stored).unwrap();
    odt.write_all(b"application/vnd.oasis.opendocument.text")
        .unwrap();
    odt.finish().unwrap();
    fs::write(dir.join("memo.docx"), ZIP).unwrap();
    fs::write(dir.join("notes.txt"), "just text").unwrap();
    fs::write(dir.join("real.zip"), ZIP).unwrap();
    let mut app = app_in(dir);
    // The same clicks do find the entry of a plain archive
    for (name, offered) in [
        ("real.zip", true),
        ("letter.odt", false),
        ("memo.docx", false),
        ("notes.txt", false),
    ] {
        select(&mut app, dir, name);
        let render = (!offered).then(|| format!("extract-menu-{name}.png"));
        assert_eq!(
            menu_offers_extract(&app, render.as_deref()),
            offered,
            "{name}"
        );
    }
}

#[test]
fn cancelling_leaves_the_folder_as_it_was() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();

    for (name, bytes) in [("photos.zip", ZIP), ("photos.tar.gz", TGZ)] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join(name), bytes).unwrap();
        fs::create_dir(dir.join("photos")).unwrap();
        fs::write(dir.join("photos/hello.txt"), "mine").unwrap();
        let mut app = app_in(dir);
        select(&mut app, dir, name);

        let id = app.pending_operation_id;
        let _queued = app.update(Message::ExtractHere(None));
        let (operation, controller) = app.pending_operations[&id].clone();
        let _ = app.update(Message::PendingCancel(id));
        let (tx, _rx) = mpsc::channel(1);
        let error = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .expect_err(name);
        let _ = app.update(Message::PendingError(id, error));

        assert!(app.dialog_pages.front().is_none(), "{name}");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2, "{name}");
        assert_eq!(fs::read_dir(dir.join("photos")).unwrap().count(), 1);
        assert_eq!(fs::read(dir.join("photos/hello.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
    }
}

/// Cut and paste onto a destination whose answer is lost: the operation the paste queued is
/// run, its error handed back, and the dialog the user is left with drawn. Saved to
/// `KTASK_ARTIFACT_DIR` when set; use `ICED_TEST_BACKEND=tiny-skia`.
#[test]
fn lost_ack_of_a_pasted_move_keeps_the_source_and_asks_to_check() {
    use crate::operation::destination::{Stage, fault::LostAck};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();

    // A folder that exists at the destination is merged file by file. Without one the
    // whole folder is renamed, and that rename is the move.
    for (merge, cancel) in [(true, false), (true, true), (false, false)] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (source, share) = (dir.join("photos"), dir.join("share"));
        fs::create_dir(&source).unwrap();
        fs::write(source.join("one.jpg"), "1").unwrap();
        fs::create_dir(&share).unwrap();
        if merge {
            fs::create_dir(share.join("photos")).unwrap();
        }
        let mut app = app_in(dir);

        let id = app.pending_operation_id;
        let _queued = app.update(Message::PasteContents(
            share.clone(),
            ClipboardPaste {
                kind: ClipboardKind::Cut { is_dnd: false },
                paths: vec![source.clone()],
            },
        ));
        let (operation, controller) = app.pending_operations[&id].clone();
        let lost = LostAck::at(Stage::Publish, &share);
        let (tx, _rx) = mpsc::channel(1);
        let error = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .expect_err("the move is not confirmed");
        drop(lost);
        if cancel {
            // Asked for too late to matter: the user still has to learn of the doubt
            let _ = app.update(Message::PendingCancel(id));
        }
        let _ = app.update(Message::PendingError(id, error));

        let kept = if merge {
            &source
        } else {
            &share.join("photos")
        };
        assert_eq!(fs::read_to_string(kept.join("one.jpg")).unwrap(), "1");
        let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
            panic!("the user is not asked to check");
        };
        assert_eq!(ids, &[id]);
        let (operation, _, cause) = &app.failed_operations[&id];
        let body = operation
            .failed_message(cause)
            .replace(['\u{2068}', '\u{2069}'], "");
        let unsure = if merge {
            share.join("photos/one.jpg")
        } else {
            share.join("photos")
        };
        assert!(
            body.starts_with(&format!(
                "Couldn't move \"photos\"\nThe destination didn't confirm that \"{}\" is \
                     complete: ",
                unsure.display()
            )),
            "{body}"
        );
        let affected_source = if merge {
            source.join("one.jpg")
        } else {
            source
        };
        assert!(
            body.contains(&format!(
                "Source to check: \"{}\".",
                affected_source.display()
            )),
            "{body}"
        );
        assert!(
            body.ends_with("Retry only the items that still need to move.")
                && !body.contains("partially completed"),
            "{body}"
        );

        if merge
            && !cancel
            && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
        {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(640.0, 420.0),
                Application::dialog(&app).expect("the failure dialog is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join("move-unconfirmed.png"))
            .expect("write the dialog render");
        }
    }
}

#[test]
fn lost_ack_after_reusing_a_move_source_reports_partial_completion() {
    use crate::operation::destination::{Stage, fault::LostAck};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let folder = dir.join("x/d");
    let source = folder.join("a");
    let dest = dir.join("dest");
    let reused = dest.join("d/a");
    let saved = dest.join("a");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(dest.join("d")).unwrap();
    fs::write(&source, "incoming from folder").unwrap();
    fs::write(&reused, "pending at merge target").unwrap();
    fs::write(&saved, "old at destination").unwrap();

    let mut app = app_in(dir);
    let id = app.pending_operation_id;
    let _queued = app.update(Message::PasteContents(
        dest,
        ClipboardPaste {
            kind: ClipboardKind::Cut { is_dnd: false },
            paths: vec![folder, reused.clone()],
        },
    ));
    let (operation, controller) = app.pending_operations[&id].clone();
    let _lost = LostAck::at(Stage::Publish, &reused);
    let (performed, mut asked) = start(operation, controller);
    let question = next_question(&mut asked);
    let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = question else {
        panic!("{question:?}");
    };
    assert_eq!(to.path_opt(), Some(&saved));
    tx.try_send(ReplaceResult::Replace(true)).unwrap();
    let error = performed.join().unwrap().expect_err("the merge timed out");
    assert!(matches!(error.kind, OperationErrorType::Unconfirmed(_)));
    let _ = app.update(Message::PendingError(id, error));

    assert_eq!(fs::read(&source).unwrap(), b"incoming from folder");
    assert_eq!(fs::read(&reused).unwrap(), b"incoming from folder");
    assert_eq!(fs::read(&saved).unwrap(), b"pending at merge target");
    assert!(matches!(
        app.dialog_pages.front(),
        Some(DialogPage::FailedOperations(ids)) if ids == &[id]
    ));
    let (operation, _, cause) = &app.failed_operations[&id];
    let body = operation
        .failed_message(cause)
        .replace(['\u{2068}', '\u{2069}'], "");
    for expected in [
        format!(
            "The destination didn't confirm that \"{}\" is complete",
            reused.display()
        ),
        format!("Source to check: \"{}\".", source.display()),
        format!(
            "The move partially completed. The last completed move was from \"{}\" to \"{}\".",
            reused.display(),
            saved.display()
        ),
        "Retry only the items that still need to move.".to_string(),
    ] {
        assert!(body.contains(&expected), "{body}");
    }

    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(780.0, 620.0),
            Application::dialog(&app).expect("the failure dialog is shown"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join("move-partially-completed.png"))
        .expect("write the dialog render");
    }
}

/// A move of a folder together with a file inside it is refused before anything moves,
/// whether pasted elsewhere, dropped on the folder's own parent or pasted into the folder,
/// and the failure dialog says how to correct the selection. Renders go to
/// `KTASK_ARTIFACT_DIR` when set; use `ICED_TEST_BACKEND=tiny-skia`.
#[test]
fn moving_a_folder_with_a_file_inside_it_moves_nothing() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
    let report = src.join("report");
    let file = report.join("q4/sales.txt");
    let notes = src.join("notes.txt");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(&file, "sales").unwrap();
    fs::write(&notes, "notes").unwrap();
    let mut app = app_in(&src);
    let pane = app.tab_model.active();
    let expected = fl!(
        "move-selected-inside",
        path = file.display().to_string(),
        folder = report.display().to_string()
    );
    let cut = |is_dnd, paths: &[&PathBuf]| ClipboardPaste {
        kind: ClipboardKind::Cut { is_dnd },
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
    };

    let routes = [
        Message::PasteContents(dest.clone(), cut(false, &[&notes, &file, &report])),
        // A drag without a key, onto the folder that holds `report`
        Message::TabMessage(
            Some(pane),
            tab::Message::Drop(Some((
                Location::Path(src.clone()),
                cut(true, &[&report, &file]),
            ))),
        ),
        Message::PasteContents(report.clone(), cut(false, &[&report, &file])),
    ];
    for route in routes {
        let id = app.pending_operation_id;
        let _queued = app.update(route);
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, _rx) = mpsc::channel(1);
        let error = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .expect_err("the selection overlaps");
        let _ = app.update(Message::PendingError(id, error));

        assert_eq!(fs::read_to_string(&file).unwrap(), "sales");
        assert_eq!(fs::read_dir(&report).unwrap().count(), 1);
        assert!(notes.exists());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        let (operation, _, cause) = &app.failed_operations[&id];
        let body = operation.failed_message(cause);
        assert!(body.contains(&expected), "{body}");
    }

    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(640.0, 520.0),
            Application::dialog(&app).expect("the failure dialog is shown"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join("move-overlapping-selection.png"))
        .expect("write the dialog render");
    }
}

/// Shift-dragging a file onto the folder already holding a different file of that name,
/// together with that file, asks what to do and gives no numbered name: the file already
/// there is left out of the move, as the selection does not overlap.
#[test]
fn shift_drop_of_a_same_named_file_asks_to_replace() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let (dest, other) = (tmp.path().join("dest"), tmp.path().join("other"));
    fs::create_dir(&dest).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(dest.join("notes.txt"), "kept").unwrap();
    fs::write(other.join("notes.txt"), "incoming").unwrap();
    let mut app = app_in(&dest);
    let pane = app.tab_model.active();
    app.modifiers = Modifiers::SHIFT;

    let id = app.pending_operation_id;
    let _queued = app.update(Message::TabMessage(
        Some(pane),
        tab::Message::Drop(Some((
            Location::Path(dest.clone()),
            ClipboardPaste {
                kind: ClipboardKind::Cut { is_dnd: true },
                paths: vec![dest.join("notes.txt"), other.join("notes.txt")],
            },
        ))),
    ));
    let (operation, controller) = app.pending_operations[&id].clone();
    let (performed, mut asked) = start(operation, controller);
    let question = next_question(&mut asked);
    let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = question else {
        panic!("{question:?}");
    };
    assert_eq!(to.path_opt(), Some(&dest.join("notes.txt")));
    tx.try_send(ReplaceResult::Cancel).unwrap();
    let _ = performed.join().unwrap();

    let names: Vec<_> = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["notes.txt"]);
    assert_eq!(fs::read_to_string(dest.join("notes.txt")).unwrap(), "kept");
    assert_eq!(
        fs::read_to_string(other.join("notes.txt")).unwrap(),
        "incoming"
    );
}

/// The setting is switched in Settings and reaches a pasted move, which then keeps its
/// source when the destination differs. Renders go to `KTASK_ARTIFACT_DIR` when set; use
/// `ICED_TEST_BACKEND=tiny-skia`.
#[test]
fn verification_chosen_in_settings_keeps_the_source_of_a_changed_move() {
    use crate::operation::verify::tamper::{Tamper, flip_a_byte};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();

    let tmp = tempfile::tempdir().unwrap();
    let other = crate::operation::test_support::dir_on_another_device(tmp.path());
    let source = tmp.path().join("report.txt");
    fs::write(&source, "the only original").unwrap();
    let mut app = app_in(tmp.path());

    let paste = |app: &mut App, kind, from: &Path, to: &Path| {
        let id = app.pending_operation_id;
        // The unrun task owns the primary controller: dropping it would cancel the job
        let task = app.update(Message::PasteContents(
            to.to_path_buf(),
            ClipboardPaste {
                kind,
                paths: vec![from.to_path_buf()],
            },
        ));
        (id, task)
    };
    let perform = |app: &App, id| {
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, _rx) = mpsc::channel(1);
        compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
    };
    let render = |element: Element<'_, Message>, size, name: &str| {
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(iced_test::core::Settings::default(), size, element)
                .snapshot(&cosmic::Theme::dark())
                .expect("render")
                .matches_image(PathBuf::from(artifacts).join(name))
                .expect("write the render");
        }
    };
    let cut = ClipboardKind::Cut { is_dnd: false };

    // Off unless asked for
    assert!(!app.config.verify_copies);
    let (id, _task) = paste(&mut app, cut, &source, other.path());
    assert!(matches!(
        app.pending_operations[&id].0,
        Operation::Move { verify: false, .. }
    ));
    app.pending_operations.remove(&id);

    // Click the switch beside its label
    render(app.settings(), PANEL, "verify-setting-off.png");
    let toggled = {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.settings(),
        );
        let label = ui
            .find("Verify copied files")
            .expect("the setting is listed")
            .bounds();
        let mut message = None;
        let mut y = label.y;
        while message.is_none() && y < label.y + 60.0 {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                PANEL,
                app.settings(),
            );
            let point = Point::new(PANEL.width - 40.0, y);
            ui.point_at(point);
            let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
            let _ = ui.simulate(iced_test::simulator::click());
            message = ui.into_messages().next();
            y += 4.0;
        }
        message.expect("the switch can be clicked")
    };
    assert!(matches!(toggled, Message::SetVerifyCopies(true)));
    let _ = app.update(toggled);
    render(app.settings(), PANEL, "verify-setting-on.png");

    let (id, _task) = paste(&mut app, cut, &source, other.path());
    let tamper = Tamper::in_dir(other.path(), flip_a_byte);
    let error = perform(&app, id).expect_err("the destination differs");
    drop(tamper);
    let _ = app.update(Message::PendingError(id, error));

    assert_eq!(fs::read_to_string(&source).unwrap(), "the only original");
    assert!(!other.path().join("report.txt").exists());
    let (operation, _, cause) = &app.failed_operations[&id];
    let body = operation
        .failed_message(cause)
        .replace(['\u{2068}', '\u{2069}'], "");
    assert!(body.starts_with("Couldn't move \"report.txt\"\n"), "{body}");
    assert!(
        body.contains("does not match the original. The original was kept."),
        "{body}"
    );
    render(
        Application::dialog(&app).expect("the failure dialog is shown"),
        Size::new(640.0, 420.0),
        "verify-failed.png",
    );
    app.dialog_pages = DialogPages::default();

    // Copy, then move: each is reported as verified only after comparing
    for (kind, word) in [(ClipboardKind::Copy, "Copied"), (cut, "Moved")] {
        let to = other.path().join(word);
        fs::create_dir(&to).unwrap();
        let (id, _task) = paste(&mut app, kind, &source, &to);
        let done = perform(&app, id).unwrap();
        let _ = app.update(Message::PendingComplete(id, done));
        let text = app.complete_operations[&id].completed_text();
        assert!(text.starts_with(&format!("{word} and verified ")), "{text}");
    }
    assert!(!source.exists());

    // A move that only renames has compared nothing, and does not claim to
    let (near, folder) = (tmp.path().join("near.txt"), tmp.path().join("folder"));
    fs::write(&near, "near").unwrap();
    fs::create_dir(&folder).unwrap();
    let (id, _task) = paste(&mut app, cut, &near, &folder);
    let done = perform(&app, id).unwrap();
    let _ = app.update(Message::PendingComplete(id, done));
    let text = app.complete_operations[&id].completed_text();
    assert!(!text.contains("verified"), "{text}");
    render(app.edit_history(), PANEL, "verify-history.png");
}

#[test]
fn invalid_input_gets_a_readable_error() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();

    let gzip = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    // A TAR that breaks off inside its only file, after a good header
    let cut_inside = {
        let data: Vec<u8> = (0..100_000u32)
            .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
            .collect();
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, "big", &data[..]).unwrap();
        let mut bytes = gzip(&tar.into_inner().unwrap());
        bytes.truncate(bytes.len() / 2);
        bytes
    };
    // The stored contents no longer match their checksum
    let mut altered = ZIP.to_vec();
    let at = altered.windows(6).position(|w| w == b"hello\n").unwrap();
    altered[at] = b'j';

    let zip = "is damaged or is not a valid ZIP archive.";
    let tgz = "is damaged or is not a gzip-compressed TAR archive.";
    // Name, content and explanation
    for (name, bytes, explanation) in [
        ("broken.zip", &b"not an archive"[..], zip),
        ("cut.zip", &ZIP[..ZIP.len() / 2], zip),
        ("altered.zip", &altered[..], zip),
        ("broken.tar.gz", &b"not an archive"[..], tgz),
        ("notes.gz", &gzip(b"a single compressed file")[..], tgz),
        ("cut.bin", &TGZ[..20], tgz),
        ("cut.tgz", &cut_inside[..], tgz),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join(name), bytes).unwrap();
        let mut app = app_in(dir);
        select(&mut app, dir, name);

        let id = extract_here(&mut app).expect_err(name);
        let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
            panic!("no failure dialog for {name}");
        };
        assert_eq!(ids, &[id]);
        let (operation, _, cause) = &app.failed_operations[&id];
        assert_eq!(
            operation
                .failed_message(cause)
                .replace(['\u{2068}', '\u{2069}'], ""),
            format!("Couldn't extract \"{name}\"\n\"{name}\" {explanation}")
        );
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "{name}");
        assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);

        if matches!(name, "cut.zip" | "notes.gz")
            && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
        {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(640.0, 360.0),
                Application::dialog(&app).expect("the failure dialog is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join(format!("extract-error-{name}.png")))
            .expect("write the dialog render");
        }
    }
}
