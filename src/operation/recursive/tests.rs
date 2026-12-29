use super::*;
use crate::operation::OperationErrorType;
use crate::operation::destination::fault::{Disconnect, LostAck};
#[cfg(target_os = "linux")]
use crate::operation::test_support::case_insensitive_drive;
use crate::operation::test_support::dir_on_another_device;
use crate::operation::verify::tamper::{Tamper, flip_a_byte};
use std::cell::RefCell;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::Arc;
use std::time::SystemTime;
use tempfile::tempdir;
use test_log::test;

const BIG: usize = 1024 * 1024;

fn replacing_context(controller: Controller) -> Context {
    Context::new(controller).on_replace(|_, _| Box::pin(async { ReplaceResult::Replace(false) }))
}

/// Whether both paths, following links, are the same file.
fn is_same_file(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(entry_id(&fs::metadata(a)?) == entry_id(&fs::metadata(b)?))
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test(compio::test)]
async fn a_staged_copy_publishes_contents_and_metadata() {
    for verify in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("big"), tmp.path().join("dst"));
        fs::write(&from, vec![b'n'; BIG]).unwrap();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o400)).unwrap();
        fs::create_dir(&to).unwrap();
        let _stage = super::super::active_copy::SmallFixture::new(&to);
        let to = to.join("big");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut context = Context::new(Controller::default())
            .with_verify(verify)
            .on_progress({
                let (seen, to) = (seen.clone(), to.clone());
                move |_, progress| {
                    let held = fs::metadata(&to).map(|there| there.len()).ok();
                    seen.borrow_mut().push((progress.current_bytes, held));
                }
            });

        context
            .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
            .await
            .unwrap();

        // The destination name is held until the copy is complete
        assert!(
            seen.borrow()
                .iter()
                .any(|&(bytes, held)| bytes > 0 && held == Some(0))
        );
        assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
        assert_eq!(names(to.parent().unwrap()), ["big"]);
        let metadata = |path: &Path| fs::metadata(path).unwrap();
        assert_eq!(metadata(&to).permissions().mode() & 0o777, 0o400);
        assert_eq!(
            metadata(&to).modified().unwrap(),
            metadata(&from).modified().unwrap()
        );
        assert_eq!(context.op_sel.selected, [to]);
    }
}

#[test(compio::test)]
async fn a_failed_or_cancelled_staged_copy_removes_its_files() {
    for cancel in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("big"), tmp.path().join("copy"));
        fs::write(&from, vec![b'n'; BIG]).unwrap();
        let _stage = super::super::active_copy::SmallFixture::new(tmp.path());
        let controller = Controller::default();
        let mut context = Context::new(controller.clone()).on_progress(move |_, progress| {
            if cancel && progress.current_bytes >= BIG as u64 / 2 {
                controller.cancel();
            }
        });
        if !cancel {
            context.fail_copy_after = Some(BIG as u64 / 2);
        }

        let result = context
            .recursive_copy_or_move([(from, to)], Method::Copy)
            .await;

        assert!(result.is_err());
        assert_eq!(names(tmp.path()), ["big"]);
    }
}

#[test(compio::test)]
async fn staged_batch_delivers_every_file_before_reporting_folder_save_failure() {
    let tmp = tempdir().unwrap();
    let to = tmp.path().join("drop");
    fs::create_dir(&to).unwrap();
    let data = vec![b'n'; BIG];
    let pairs: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|name| {
            let from = tmp.path().join(name);
            fs::write(&from, &data).unwrap();
            (from, to.join(name))
        })
        .collect();
    let _stage = super::super::active_copy::SmallFixture::new(&to);
    fs::set_permissions(&to, fs::Permissions::from_mode(0o300)).unwrap();
    let cannot_read = fs::File::open(&to).is_err();

    let mut context = Context::new(Controller::default());
    let result = context
        .recursive_copy_or_move(pairs.clone(), Method::Copy)
        .await;
    fs::set_permissions(&to, fs::Permissions::from_mode(0o700)).unwrap();

    if cannot_read {
        let error = result.err().expect("folder saving should fail").to_string();
        let expected = fl!("step-save", name = "drop", cause = "Permission denied");
        assert_eq!(error, expected);
    } else {
        assert!(result.is_ok());
    }
    assert_eq!(context.totals.files_done, 2);
    assert_eq!(names(&to), ["first", "second"]);
    for (from, to) in pairs {
        assert_eq!(fs::read(from).unwrap(), data);
        assert_eq!(fs::read(to).unwrap(), data);
    }
}

#[test(compio::test)]
async fn staged_copy_cleanup_does_not_require_no_replace_rename_for_private_data() {
    use crate::operation::destination::fault::UnsupportedRename;
    for cancel in [false, true] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("big");
        let to = tmp.path().join("copy");
        let data = vec![b'n'; BIG];
        fs::write(&from, &data).unwrap();
        let _stage = super::super::active_copy::SmallFixture::new(tmp.path());
        let _unsupported = UnsupportedRename::in_folder(tmp.path());
        let controller = Controller::default();
        let mut context = Context::new(controller.clone()).on_progress(move |_, progress| {
            if cancel && progress.current_bytes >= BIG as u64 / 2 {
                controller.cancel();
            }
        });
        if !cancel {
            context.fail_copy_after = Some(BIG as u64 / 2);
        }

        let result = context
            .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
            .await;
        let error = result.err().expect("copy stopped").to_string();
        assert!(error.contains(&to.display().to_string()), "{error}");
        // The public empty name cannot be removed safely without no-replace rename.
        assert_eq!(names(tmp.path()), ["big", "copy"]);
        assert_eq!(fs::read(&to).unwrap(), b"");
        assert_eq!(fs::read(&from).unwrap(), data);
    }
}

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    fs::write(src.join("a.txt"), vec![b'n'; BIG]).unwrap();
    fs::write(dst.join("a.txt"), "old").unwrap();
    (tmp, src.join("a.txt"), dst.join("a.txt"))
}

fn assert_untouched(dst: &Path) {
    assert_eq!(fs::read_to_string(dst).unwrap(), "old");
    assert_eq!(names(dst.parent().unwrap()), ["a.txt"]);
}

/// The op moving the `BIG` bytes of `from` to `to`, to run a step of it directly.
fn lone_move(from: &Path, to: &Path) -> (Op, Progress) {
    let op = Op {
        selected: Rc::new(Selected {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        }),
        kind: OpKind::Move {
            cross_device_copy: true,
        },
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        skipped: Rc::new(Skip {
            normal: Cell::new(false),
            cleanup: Cell::new(false),
            keep_source: Rc::new(Cell::new(false)),
            commit: Cell::default(),
            source_id: None,
            linked_apart: Cell::new(false),
            verified_at: OnceCell::new(),
            relocated_to: OnceCell::new(),
            counted: Cell::new(false),
        }),
        is_cleanup: false,
        bytes: BIG as u64,
        planned_link: None,
    };
    let progress = Progress {
        current_ops: 0,
        total_ops: 1,
        current_bytes: 0,
        total_bytes: None,
        bytes_before: 0,
        item_bytes: BIG as u64,
        all_bytes: Some(BIG as u64),
        files_done: 0,
        total_files: 1,
        verifying: None,
    };
    (op, progress)
}

#[test(compio::test)]
async fn failed_source_open_only_removes_staging_acquired_by_the_move() {
    for occupied in [true, false] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("from");
        let to = tmp.path().join("to");
        let earlier = tmp.path().join("earlier");
        let away = tmp.path().join("away");
        fs::write(&from, "incoming").unwrap();
        fs::write(&to, "old").unwrap();
        fs::write(&earlier, "earlier output").unwrap();

        let staged = Rc::new(OnceCell::new());
        let staged_path = staged.clone();
        let mut ctx = Context::new(Controller::default());
        ctx.moving = true;
        let (incoming, held) = (from.clone(), away.clone());
        ctx.before_copy_open = Some(Box::new(move |staging| {
            if occupied {
                // Model a batch item already delivered under the staging name.
                fs::rename(&earlier, staging).unwrap();
            }
            fs::rename(&incoming, &held).unwrap();
            staged_path.set(staging.to_owned()).unwrap();
        }));
        let (mut op, progress) = lone_move(&from, &to);
        // Enter the native copy fallback used for cross-device replacement.
        let result = op.run_inner_copy(&mut ctx, progress, Some(true)).await;
        let error = result.err().expect("the source open must fail");
        let Failure::Failed {
            step: Step::Read,
            cause: Cause::Io(cause),
        } = error
        else {
            panic!("{error}");
        };
        assert_eq!(cause.kind(), io::ErrorKind::NotFound);
        let staging = staged.get().unwrap();
        if occupied {
            assert_eq!(fs::read(staging).unwrap(), b"earlier output");
        } else {
            assert!(!staging.exists());
        }
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert_eq!(fs::read(&away).unwrap(), b"incoming");

        fs::rename(&away, &from).unwrap();
        replacing_context(Controller::default())
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await
            .unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"incoming");
        assert!(!from.exists());
        if occupied {
            assert_eq!(fs::read(staging).unwrap(), b"earlier output");
        }
    }
}

const MOVE: Method = Method::Move {
    cross_device_copy: false,
};

/// How a file gets its name at the destination.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    QuickMove,
    LinkedMove,
    /// On a filesystem without hard links, such as a GVFS mount
    RenamedMove,
    Copy,
    /// Large enough to hold the name with an empty file while it runs
    StagedCopy,
    #[cfg(feature = "gvfs")]
    GioCopy,
    #[cfg(feature = "gvfs")]
    GioMove,
}

const ROUTES: &[Route] = &[
    Route::QuickMove,
    Route::LinkedMove,
    Route::RenamedMove,
    Route::Copy,
    Route::StagedCopy,
    #[cfg(feature = "gvfs")]
    Route::GioCopy,
    #[cfg(feature = "gvfs")]
    Route::GioMove,
];

/// Bring `from` to the free name `to`, where `late` puts something once the name has been
/// checked. Returns the result and the number of questions answered with `answer`.
async fn with_late_arrival(
    route: Route,
    from: &Path,
    to: &Path,
    answer: ReplaceResult,
    late: impl FnOnce(&Path) + 'static,
) -> (Result<OpFlow, OperationError>, usize) {
    let questions = Rc::new(Cell::new(0));
    let asked = questions.clone();
    let mut ctx = Context::new(Controller::default()).on_replace(move |_, conflicts| {
        assert_eq!(conflicts, 1);
        asked.set(asked.get() + 1);
        Box::pin(async move { answer })
    });
    let mut pairs = vec![(from.to_path_buf(), to.to_path_buf())];
    let mut method = MOVE;
    let _stage = (route == Route::StagedCopy)
        .then(|| super::super::active_copy::SmallFixture::new(to.parent().unwrap()));
    match route {
        Route::QuickMove => {
            let late = Cell::new(Some(late));
            let (renamed, pending) = crate::operation::rename_move_items(
                pairs,
                &mut MoveDestinations::default(),
                &mut OperationSelection::default(),
                &Controller::default(),
                async |from, to| {
                    late.take().unwrap()(to);
                    crate::operation::rename_item(from, to).await
                },
            )
            .await
            .unwrap();
            assert_eq!(renamed, 0);
            pairs = pending;
        }
        Route::LinkedMove => {
            ctx.before_hard_link = Some(Box::new(move |to| {
                late(to);
                Ok(())
            }));
        }
        Route::RenamedMove => {
            ctx.before_hard_link = Some(Box::new(move |to| {
                late(to);
                Err(io::Error::from_raw_os_error(libc::EPERM))
            }));
        }
        Route::Copy => {
            method = Method::Copy;
            ctx.before_copy_open = Some(Box::new(late));
        }
        Route::StagedCopy => {
            method = Method::Copy;
            let (late, to) = (Cell::new(Some(late)), to.to_path_buf());
            ctx = ctx.on_progress(move |_, progress| {
                if progress.current_bytes > 0
                    && let Some(late) = late.take()
                {
                    assert_eq!(fs::metadata(&to).unwrap().len(), 0);
                    fs::remove_file(&to).unwrap();
                    late(&to);
                }
            });
        }
        #[cfg(feature = "gvfs")]
        Route::GioCopy | Route::GioMove => {
            if route == Route::GioCopy {
                method = Method::Copy;
            }
            // The native create finds the name taken, but fails as on storage that cannot
            // create files that way, so GIO starts with the other file already there
            ctx.refuse_create = true;
            ctx.force_gio_copy = true;
            ctx.before_copy_open = Some(Box::new(late));
        }
    }
    let result = ctx.recursive_copy_or_move(pairs, method).await;
    (result, questions.get())
}

#[test(compio::test)]
async fn a_file_that_takes_the_name_late_is_asked_about_and_kept() {
    for &route in ROUTES {
        // A name held by a staged copy is lost to the copy: see
        // `a_large_copy_that_loses_its_held_name_fails_and_leaves_the_other_file`
        if route == Route::StagedCopy {
            continue;
        }
        for answer in [
            ReplaceResult::Replace(false),
            ReplaceResult::KeepBoth(false),
            ReplaceResult::Skip(false),
            ReplaceResult::Cancel,
        ] {
            let what = format!("{route:?} {answer:?}");
            let (_tmp, from, to) = fixture();
            fs::remove_file(&to).unwrap();

            let (result, questions) = with_late_arrival(route, &from, &to, answer, |to| {
                fs::write(to, "theirs").unwrap();
            })
            .await;

            result.unwrap_or_else(|err| panic!("{what}: {err}"));
            assert_eq!(questions, 1, "{what}");
            let replaced = matches!(answer, ReplaceResult::Replace(_));
            let delivered = replaced || answer == ReplaceResult::KeepBoth(false);
            let numbered = format!("a ({} 1).txt", fl!("copy_noun"));
            let expected = if answer == ReplaceResult::KeepBoth(false) {
                vec![numbered.as_str(), "a.txt"]
            } else {
                vec!["a.txt"]
            };
            assert_eq!(names(to.parent().unwrap()), expected, "{what}");
            if replaced {
                assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG], "{what}");
            } else {
                assert_eq!(fs::read(&to).unwrap(), b"theirs", "{what}");
            }
            if answer == ReplaceResult::KeepBoth(false) {
                let copy = to.with_file_name(numbered);
                assert_eq!(fs::read(copy).unwrap(), vec![b'n'; BIG], "{what}");
            }
            let copies = matches!(route, Route::Copy | Route::StagedCopy);
            #[cfg(feature = "gvfs")]
            let copies = copies || route == Route::GioCopy;
            assert_eq!(from.exists(), copies || !delivered, "{what}");
        }
    }
}

#[test(compio::test)]
async fn keep_both_takes_the_next_name_when_the_numbered_one_is_taken_late() {
    for &route in ROUTES {
        // A quick move is not tried for a name that is taken from the start, and the empty
        // file of a staged copy is looked up under the first name
        if matches!(route, Route::QuickMove | Route::StagedCopy) {
            continue;
        }
        let (_tmp, from, to) = fixture();
        let answer = ReplaceResult::KeepBoth(false);
        let (result, questions) = with_late_arrival(route, &from, &to, answer, |to| {
            fs::write(to, "theirs").unwrap();
        })
        .await;

        result.unwrap_or_else(|err| panic!("{route:?}: {err}"));
        assert_eq!(questions, 1, "{route:?}");
        let numbered = |n| to.with_file_name(format!("a ({} {n}).txt", fl!("copy_noun")));
        assert_eq!(fs::read(&to).unwrap(), b"old", "{route:?}");
        assert_eq!(fs::read(numbered(1)).unwrap(), b"theirs", "{route:?}");
        assert_eq!(fs::read(numbered(2)).unwrap(), vec![b'n'; BIG], "{route:?}");
    }
}

#[test(compio::test)]
async fn a_folder_that_takes_the_name_late_stops_with_an_explanation() {
    for &route in ROUTES {
        let (_tmp, from, to) = fixture();
        fs::remove_file(&to).unwrap();
        let answer = ReplaceResult::Replace(false);
        let (result, questions) = with_late_arrival(route, &from, &to, answer, |to| {
            fs::create_dir(to).unwrap();
        })
        .await;

        let message = result
            .err()
            .unwrap_or_else(|| panic!("{route:?}: nothing to replace"))
            .to_string();
        if route != Route::QuickMove {
            let name = to.file_name().unwrap().to_string_lossy();
            let expected = if route == Route::StagedCopy {
                fl!("copy-name-lost", name = name)
            } else {
                fl!("destination-name-taken", name = name)
            };
            assert!(message.contains(&expected), "{route:?}: {message}");
        }
        assert_eq!(questions, 0, "{route:?}");
        assert!(to.is_dir(), "{route:?}");
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG], "{route:?}");
    }
}

/// What another program does to the name a large copy holds with an empty file.
#[derive(Clone, Copy, Debug)]
enum Taking {
    Replaced,
    ReplacedEmpty,
    WrittenTo,
    Touched,
}

const TAKINGS: [Taking; 4] = [
    Taking::Replaced,
    Taking::ReplacedEmpty,
    Taking::WrittenTo,
    Taking::Touched,
];

/// Does `taking` to the held name `to`, returning what is left there.
fn take_name(taking: Taking, to: &Path) -> Vec<u8> {
    let theirs = to.with_file_name("theirs");
    match taking {
        Taking::Replaced => {
            fs::write(&theirs, "theirs").unwrap();
            fs::rename(&theirs, to).unwrap();
        }
        Taking::ReplacedEmpty => {
            fs::File::create(&theirs).unwrap();
            fs::rename(&theirs, to).unwrap();
        }
        Taking::WrittenTo => fs::write(to, "theirs").unwrap(),
        Taking::Touched => fs::File::options()
            .write(true)
            .open(to)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap(),
    }
    fs::read(to).unwrap()
}

#[test(compio::test)]
async fn a_large_copy_that_loses_its_held_name_fails_and_leaves_the_other_file() {
    for taking in TAKINGS {
        for verify in [false, true] {
            let what = format!("{taking:?} verify={verify}");
            let tmp = tempdir().unwrap();
            let [from, to] = ["from", "to"].map(|n| tmp.path().join(n));
            fs::create_dir(&from).unwrap();
            fs::write(from.join("big"), vec![b'n'; BIG]).unwrap();
            let source = fs::metadata(from.join("big")).unwrap();
            let _stage = super::super::active_copy::SmallFixture::new(&to);
            let copy = to.join("big");
            let left = Rc::new(RefCell::new(None));
            let mut context = Context::new(Controller::default())
                .with_verify(verify)
                .on_replace(|_, _| panic!("asked about a name the copy held"))
                .on_progress({
                    let (copy, left) = (copy.clone(), left.clone());
                    move |_, progress| {
                        if progress.current_bytes > 0 && left.borrow().is_none() {
                            assert_eq!(fs::read(&copy).unwrap(), b"", "held while copying");
                            *left.borrow_mut() = Some(take_name(taking, &copy));
                        }
                    }
                });

            let error = context
                .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
                .await
                .err()
                .unwrap_or_else(|| panic!("{what}: reported as copied"))
                .to_string();

            assert!(
                error.contains(&fl!("copy-name-lost", name = "to/big")),
                "{what}: {error}"
            );
            let left = left.take().expect("the name was taken");
            assert_eq!(fs::read(&copy).unwrap(), left, "{what}");
            assert_eq!(names(&to), ["big"], "{what}");
            let now = fs::metadata(from.join("big")).unwrap();
            assert_eq!(
                fs::read(from.join("big")).unwrap(),
                vec![b'n'; BIG],
                "{what}"
            );
            assert_eq!(
                now.modified().unwrap(),
                source.modified().unwrap(),
                "{what}"
            );
            // Only the folder that was made is shown
            assert_eq!(context.op_sel.selected, std::slice::from_ref(&to), "{what}");
            assert_eq!(context.totals.files_done, 0, "{what}");
            assert_eq!(context.op_sel.verified, 0, "{what}");
        }
    }
}

#[test(compio::test)]
async fn a_failed_copy_removes_its_own_file_and_not_one_that_replaced_it() {
    for replaced in [false, true] {
        let (_tmp, from, to) = fixture();
        fs::remove_file(&to).unwrap();
        let theirs = from.with_file_name("theirs");
        fs::write(&theirs, "theirs").unwrap();
        let mut ctx = Context::new(Controller::default()).on_progress({
            let to = to.clone();
            move |_, progress| {
                if replaced && progress.current_bytes > 0 && theirs.exists() {
                    fs::rename(&theirs, &to).unwrap();
                }
            }
        });
        ctx.fail_copy_after = Some(512 * 1024);

        let result = ctx
            .recursive_copy_or_move([(from, to.clone())], Method::Copy)
            .await;

        let error = result.err().expect("the copy must fail");
        assert!(matches!(error.kind, OperationErrorType::Generic(_)));
        assert_eq!(fs::read(&to).ok(), replaced.then(|| b"theirs".to_vec()));
    }
}

#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn a_failed_gio_copy_leaves_its_file_and_says_where_to_check() {
    for method in [Method::Copy, MOVE] {
        let (_tmp, from, to) = fixture();
        fs::remove_file(&to).unwrap();
        let mut ctx = Context::new(Controller::default());
        ctx.force_gio_copy = true;
        ctx.gio_error = Some(gio::IOErrorEnum::NoSpace);

        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await;

        let error = result.err().expect("the copy must fail");
        assert!(matches!(error.kind, OperationErrorType::LeftBehind { .. }));
        let message = error.to_string();
        let path = to.display().to_string();
        assert!(message.contains("injected failure"), "{message}");
        let note = fl!("partial-left-behind", path = path);
        assert!(message.contains(&note), "{message}");
        assert!(to.exists());
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    }
}

/// A service cancellation reply at a remote destination confirms the reported cancellation,
/// but does not establish whether outstanding writes have finished.
#[cfg(feature = "gvfs")]
#[test]
fn gio_cancellation_reply_describes_the_remote_uncertainty() {
    let (_tmp, from, to) = fixture();
    let (op, _) = lone_move(&from, &to);
    let reply = glib::Error::new(gio::IOErrorEnum::Cancelled, "cancelled");
    let error = op.gio_stopped(Some(Err(reply)), true);
    let OperationErrorType::Unconfirmed(message) = error.kind else {
        panic!("{error}");
    };
    assert!(message.contains(&to.display().to_string()), "{message}");
    assert!(message.contains(&from.display().to_string()), "{message}");
    assert!(
        message.contains("destination may still change"),
        "{message}"
    );
    assert!(message.contains("Check it before retrying"), "{message}");
}

#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn cancelling_gio_replacement_leaves_the_original_and_the_staged_file() {
    for method in [Method::Copy, MOVE] {
        let (_tmp, from, to) = fixture();
        let controller = Controller::default();
        let stopped = controller.clone();
        let staged = Arc::new(std::sync::Mutex::new(None));
        let staging_path = staged.clone();
        let mut ctx = replacing_context(controller).on_progress(move |op, progress| {
            if progress.total_bytes.is_some() {
                *staging_path.lock().unwrap() = Some(op.to.clone());
            }
        });
        ctx.force_gio_copy = true;
        let worker_path = staged.clone();
        ctx.before_gio_start = Some(Box::new(move |cancellable| {
            // Leave a file at the staging name at the point the service takes over.
            let path = worker_path.lock().unwrap().clone().unwrap();
            fs::write(&path, b"possible partial").unwrap();
            stopped.cancel();
            let start = Instant::now();
            while !cancellable.is_cancelled() {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        }));

        let error = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await
            .err()
            .expect("the replacement must stop");
        let staged = staged.lock().unwrap().clone().unwrap();
        assert!(error.to_string().contains(&staged.display().to_string()));
        assert_eq!(fs::read(staged).unwrap(), b"possible partial");
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    }
}

/// A move whose replacement GIO did not confirm keeps its source and the staged copy.
#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn an_unconfirmed_gio_replacement_names_its_staged_copy() {
    let (_tmp, from, to) = fixture();
    let mut ctx = replacing_context(Controller::default());
    ctx.force_gio_copy = true;
    ctx.gio_error = Some(gio::IOErrorEnum::TimedOut);

    let error = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .err()
        .expect("the move is not confirmed");

    let OperationErrorType::Unconfirmed(message) = error.kind else {
        panic!("{error}");
    };
    assert_eq!(fs::read_to_string(&to).unwrap(), "old");
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    let staged: Vec<_> = names(to.parent().unwrap())
        .into_iter()
        .filter(|name| name != "a.txt")
        .collect();
    let [staged] = staged.as_slice() else {
        panic!("{staged:?}");
    };
    let path = to.with_file_name(staged).display().to_string();
    assert!(
        message.contains(&fl!("partial-left-behind", path = path)),
        "{message}"
    );
    assert_eq!(
        fs::read(to.with_file_name(staged)).unwrap(),
        vec![b'n'; BIG]
    );
}

/// Storage that refuses to create the file natively and through GIO gets nothing written.
#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn a_destination_that_refuses_new_files_says_how_to_go_on() {
    use std::os::unix::fs::PermissionsExt;
    for method in [Method::Copy, MOVE] {
        let (_tmp, from, to) = fixture();
        fs::remove_file(&to).unwrap();
        let folder = to.parent().unwrap();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
        let mut ctx = Context::new(Controller::default());
        ctx.force_gio_copy = true;

        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await;

        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        let message = result.err().expect("nothing can be created").to_string();
        let name = to.file_name().unwrap().to_string_lossy();
        assert!(
            message.contains(&fl!("copy-not-created", name = name)),
            "{message}"
        );
        assert!(!to.exists());
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    }
}

/// A large copy that cannot remove its partial data names where it is.
#[test(compio::test)]
async fn a_failed_staged_copy_names_partial_data_it_could_not_remove() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, from, to) = fixture();
    fs::remove_file(&to).unwrap();
    let folder = to.parent().unwrap().to_path_buf();
    let _stage = super::super::active_copy::SmallFixture::new(&folder);
    let locked = folder.clone();
    let mut ctx = Context::new(Controller::default()).on_progress(move |_, progress| {
        if progress.current_bytes > 0 {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        }
    });
    ctx.fail_copy_after = Some(256 * 1024);

    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
        .await;

    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    let error = result.err().expect("the copy must fail");
    assert!(matches!(error.kind, OperationErrorType::LeftBehind { .. }));
    let partial = names(&folder)
        .into_iter()
        .find(|name| name.ends_with(".part"))
        .expect("the partial data stays");
    let path = folder.join(partial).display().to_string();
    let message = error.to_string();
    assert!(
        message.contains(&fl!("partial-left-behind", path = path)),
        "{message}"
    );
}

/// Without hard links a move renames the file, which then is moved even if saving fails.
#[test(compio::test)]
async fn a_renamed_file_that_is_not_saved_is_reported_as_moved() {
    let (_tmp, from, to) = fixture();
    fs::remove_file(&to).unwrap();
    let mut ctx = Context::new(Controller::default());
    ctx.before_hard_link = Some(Box::new(|_| Err(io::Error::from_raw_os_error(libc::EPERM))));
    let gone = Disconnect::at(Stage::Save, to.parent().unwrap());

    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    assert!(gone.happened());
    drop(gone);
    let message = unconfirmed(result);
    let partial = fl!(
        "move-unconfirmed-partial",
        from = from.display().to_string(),
        to = to.display().to_string()
    )
    .replace(['\u{2068}', '\u{2069}'], "");
    assert!(message.contains(&partial), "{message}");
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
    // An uncertain result is logged like any other failure
    let logged = ctx.logged.borrow().join("\n");
    for expected in [&from.display().to_string(), &to.display().to_string()] {
        assert!(logged.contains(expected), "{expected:?} not in {logged}");
    }
}

#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn a_failed_gio_replacement_keeps_the_old_file_and_leaves_nothing() {
    for refusal in [gio::IOErrorEnum::NoSpace, gio::IOErrorEnum::NotSupported] {
        for method in [Method::Copy, MOVE] {
            let (_tmp, from, to) = fixture();
            let mut ctx = replacing_context(Controller::default());
            ctx.force_gio_copy = true;
            ctx.gio_error = Some(refusal);

            let error = ctx
                .recursive_copy_or_move([(from.clone(), to.clone())], method)
                .await
                .err()
                .expect("the file service refused the replacement");

            if refusal == gio::IOErrorEnum::NotSupported {
                let name = from.file_name().unwrap().to_string_lossy();
                assert!(
                    error
                        .to_string()
                        .contains(&fl!("gio-copy-unsupported", name = name)),
                    "{error}"
                );
            }
            assert_untouched(&to);
            assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
        }
    }
}

/// The message of a move that ended without knowing about the destination.
fn unconfirmed(result: Result<OpFlow, OperationError>) -> String {
    match result.map(|_| ()).unwrap_err().kind {
        OperationErrorType::Unconfirmed(message) => message.replace(['\u{2068}', '\u{2069}'], ""),
        other => panic!("not reported as unconfirmed: {other:?}"),
    }
}

#[test(compio::test)]
async fn lost_ack_of_a_new_link_keeps_the_source_tree() {
    let tmp = tempdir().unwrap();
    let (from, dst) = (make_tree(tmp.path()), tmp.path().join("dst"));
    let _lost = LostAck::at(Stage::Publish, &dst);

    let result = Context::new(Controller::default())
        .recursive_copy_or_move([(from.clone(), dst.join("tree"))], MOVE)
        .await;

    let message = unconfirmed(result);
    assert!(message.contains(&dst.join("tree").display().to_string()));
    assert!(message.contains("Check the original source paths and their destinations"));
    assert_tree_complete(&from);
}

/// The link under a temporary name, and the rename of it over the existing file.
#[test(compio::test)]
async fn lost_ack_while_replacing_keeps_the_source() {
    for rename in [false, true] {
        let (_tmp, from, to) = fixture();
        let lost_at = if rename {
            to.clone()
        } else {
            to.parent().unwrap().to_path_buf()
        };
        let _lost = LostAck::at(Stage::Publish, &lost_at);

        let result = replacing_context(Controller::default())
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await;

        let message = unconfirmed(result);
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
        let parent = to.parent().unwrap();
        let there = fs::read(&to).unwrap();
        if rename {
            assert_eq!(names(parent), ["a.txt"]);
            assert_eq!(there, vec![b'n'; BIG]);
        } else {
            assert_eq!(there, b"old");
            let entries = names(parent);
            let [stage, destination] = entries.as_slice() else {
                panic!("expected the reported staging link and the old destination: {entries:?}");
            };
            assert_eq!(destination, "a.txt");
            assert!(stage.starts_with(".astrofarer-"));
            let stage = parent.join(stage);
            assert!(message.contains(&stage.display().to_string()), "{message}");
            assert_eq!(fs::read(stage).unwrap(), vec![b'n'; BIG]);
        }
    }
}

#[test(compio::test)]
async fn hard_link_timeout_before_creation_keeps_an_occupied_staging_name() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("from");
    let to = tmp.path().join("to");
    let earlier = tmp.path().join("earlier");
    fs::write(&from, "incoming").unwrap();
    fs::write(&to, "old").unwrap();
    fs::write(&earlier, "earlier output").unwrap();

    let staged = Rc::new(OnceCell::new());
    let path = staged.clone();
    let mut ctx = replacing_context(Controller::default());
    ctx.before_hard_link = Some(Box::new(move |staging| {
        // Model a quick rename already delivered here and a request that never created a link.
        fs::rename(&earlier, staging).unwrap();
        path.set(staging.to_owned()).unwrap();
        Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
    }));
    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;
    let stage = staged.get().unwrap();
    let message = unconfirmed(result);
    assert!(message.contains(&stage.display().to_string()), "{message}");
    assert_eq!(fs::read(stage).unwrap(), b"earlier output");
    assert_eq!(fs::read(&from).unwrap(), b"incoming");
    assert_eq!(fs::read(&to).unwrap(), b"old");

    replacing_context(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .unwrap();
    assert!(!from.exists());
    assert_eq!(fs::read(to).unwrap(), b"incoming");
    assert_eq!(fs::read(stage).unwrap(), b"earlier output");
}

#[test(compio::test)]
async fn lost_ack_of_a_symlink_keeps_the_source() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("link"), tmp.path().join("moved"));
    symlink("target", &from).unwrap();
    let _lost = LostAck::at(Stage::Publish, &to);

    let result = Context::new(Controller::default())
        .recursive_copy_or_move([(from.clone(), to)], MOVE)
        .await;

    unconfirmed(result);
    assert_eq!(fs::read_link(&from).unwrap(), Path::new("target"));
}

/// Saving the folder entries is the last answer before the sources are removed.
#[test(compio::test)]
async fn lost_ack_of_saving_keeps_the_source_tree() {
    let tmp = tempdir().unwrap();
    let (from, dst) = (make_tree(tmp.path()), tmp.path().join("dst"));
    let _lost = LostAck::at(Stage::Save, &dst);

    let result = Context::new(Controller::default())
        .recursive_copy_or_move([(from.clone(), dst.join("tree"))], MOVE)
        .await;

    unconfirmed(result);
    assert_tree_complete(&from);
    assert_tree_complete(&dst.join("tree"));
}

/// As to a mounted drive: the move copies, and the answer to saving the copy is lost.
#[test(compio::test)]
async fn lost_ack_of_a_copy_keeps_the_source_and_the_move_can_be_retried() {
    let (_tmp, from, _) = fixture();
    let dst = dir_on_another_device(&from);
    let to = dst.path().join("a.txt");

    let lost = LostAck::at(Stage::Save, dst.path());
    let result = Context::new(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;
    drop(lost);

    assert!(unconfirmed(result).contains(&to.display().to_string()));
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);

    replacing_context(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .ok()
        .unwrap();
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
    assert_eq!(names(dst.path()), ["a.txt"]);
}

/// A copy removes nothing, so it fails as it did before.
#[test(compio::test)]
async fn lost_ack_of_a_copy_that_is_not_a_move_is_an_ordinary_failure() {
    let tmp = tempdir().unwrap();
    let (from, dst) = (make_tree(tmp.path()), tmp.path().join("dst"));
    let _lost = LostAck::at(Stage::Save, &dst);

    let result = Context::new(Controller::default())
        .recursive_copy_or_move([(from.clone(), dst.join("tree"))], Method::Copy)
        .await;

    let error = result.map(|_| ()).unwrap_err();
    assert!(matches!(error.kind, OperationErrorType::Generic(_)));
    assert_tree_complete(&from);
}

#[cfg(feature = "gvfs")]
#[test]
fn a_gio_copy_is_unconfirmed_unless_gio_says_why_it_did_not_happen() {
    use gio::IOErrorEnum;

    let after = |kind| {
        let error = glib::Error::new(kind, "cause");
        matches!(
            unconfirmed_gio(Failure::service(Step::Service, error)),
            Failure::Unconfirmed(_)
        )
    };
    for lost in [
        IOErrorEnum::TimedOut,
        IOErrorEnum::BrokenPipe,
        IOErrorEnum::NotConnected,
        IOErrorEnum::Failed,
    ] {
        assert!(after(lost), "{lost:?}");
    }
    for refused in [
        IOErrorEnum::NoSpace,
        IOErrorEnum::PermissionDenied,
        IOErrorEnum::ReadOnly,
        IOErrorEnum::Cancelled,
    ] {
        assert!(!after(refused), "{refused:?}");
    }
}

#[test(compio::test)]
async fn replace_copy_failing_part_way_keeps_destination() {
    let (_tmp, from, to) = fixture();
    let mut ctx = replacing_context(Controller::default());
    ctx.fail_copy_after = Some(256 * 1024);

    let result = ctx
        .recursive_copy_or_move([(from, to.clone())], Method::Copy)
        .await;

    assert!(result.is_err());
    assert_untouched(&to);
}

#[test(compio::test)]
async fn replace_copy_cancelled_keeps_destination() {
    let (_tmp, from, to) = fixture();
    let controller = Controller::default();
    let cancel = controller.clone();
    let mut ctx = replacing_context(controller).on_progress(move |_, progress| {
        if progress.current_bytes >= 256 * 1024 {
            cancel.cancel();
        }
    });

    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
        .await;

    assert!(!matches!(result, Ok(OpFlow::Continue)));
    assert_untouched(&to);
    assert_eq!(fs::read(&from).unwrap().len(), BIG);
}

#[test(compio::test)]
async fn replace_cross_device_move_fallback_failing_keeps_both_files() {
    let (_tmp, from, to) = fixture();
    let mut ctx = replacing_context(Controller::default());
    ctx.fail_copy_after = Some(256 * 1024);

    // The copy fallback used by moves across devices, after the conflict was resolved
    let (mut op, progress) = lone_move(&from, &to);
    assert!(
        op.run_inner_copy(&mut ctx, progress, Some(true))
            .await
            .is_err()
    );

    assert_untouched(&to);
    assert!(from.exists());
    assert_eq!(op.to, to);
    assert!(matches!(op.skipped.commit.get(), Commit::Incomplete));
}

#[test(compio::test)]
async fn an_item_that_is_already_at_its_destination_stays_and_the_others_go_on() {
    for (moving, linked) in [(false, false), (true, false), (true, true)] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("dir");
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("empty")).unwrap();
        fs::write(dir.join("a.txt"), "precious").unwrap();
        fs::write(tree.join("leaf"), "leaf").unwrap();
        symlink("leaf", tree.join("link")).unwrap();
        if linked {
            // Another name elsewhere must not make the file look like two entries here
            fs::hard_link(dir.join("a.txt"), tmp.path().join("other name")).unwrap();
        }
        let other = tmp.path().join("other");
        fs::write(&other, "other").unwrap();
        let alias = tmp.path().join("alias");
        symlink(&dir, &alias).unwrap();

        let mut ctx = Context::new(Controller::default())
            .on_replace(|op, _| panic!("asked about {}", op.from.display()));
        ctx.recursive_copy_or_move(
            [
                (dir.join("a.txt"), alias.join("a.txt")),
                (tree.clone(), alias.join("tree")),
                (other.clone(), alias.join("other")),
            ],
            if moving { MOVE } else { Method::Copy },
        )
        .await
        .unwrap();

        assert_eq!(names(&dir), ["a.txt", "other", "tree"]);
        assert_eq!(names(&tree), ["empty", "leaf", "link"]);
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"precious");
        assert_eq!(fs::read(tree.join("link")).unwrap(), b"leaf");
        assert_eq!(fs::read(dir.join("other")).unwrap(), b"other");
        assert_eq!(other.exists(), !moving);
        if moving {
            assert_eq!(ctx.op_sel.moved, [(other, alias.join("other"))]);
        }
    }
}

#[test(compio::test)]
async fn a_move_replaces_a_link_to_its_source() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("source"), tmp.path().join("destination"));
    fs::write(&from, "precious").unwrap();
    symlink(&from, &to).unwrap();

    let result = move_interrupted(&from, &to, Controller::default(), || {}).await;

    assert!(result.unwrap() == OpFlow::Continue);
    assert_eq!(names(tmp.path()), ["destination"]);
    assert!(fs::symlink_metadata(&to).unwrap().is_file());
    assert_eq!(fs::read_to_string(&to).unwrap(), "precious");
}

#[test(compio::test)]
async fn a_moved_link_meets_a_matching_link_that_leads_through_it() {
    for destination in ["a/b/report", "a/b/c/report"] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("a/report");
        let to = tmp.path().join(destination);
        fs::create_dir_all(tmp.path().join("a/b/c")).unwrap();
        fs::write(tmp.path().join("report"), "original").unwrap();
        for link in ["a/report", "a/b/report", "a/b/c/report"] {
            symlink("../report", tmp.path().join(link)).unwrap();
        }

        let moved = move_interrupted(&from, &to, Controller::default(), || {}).await;

        assert!(moved.unwrap() == OpFlow::Continue);
        assert!(fs::symlink_metadata(&from).is_err());
        assert_eq!(fs::read_link(&to).unwrap(), Path::new("../report"));
        assert_eq!(fs::read(tmp.path().join("report")).unwrap(), b"original");
    }
}

#[test(compio::test)]
async fn move_retry_finishes_a_symlink_alias_with_an_unavailable_referent() {
    for inaccessible in [false, true] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("in/tree");
        let to = tmp.path().join("in/archive/tree");
        let external = tmp.path().join("tree");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        let target = Path::new("../../tree/link");
        symlink(target, from.join("link")).unwrap();
        if inaccessible {
            fs::create_dir(&external).unwrap();
            fs::write(external.join("link"), "external").unwrap();
            fs::set_permissions(&external, fs::Permissions::from_mode(0o000)).unwrap();
        }

        let controller = Controller::default();
        let cancel = controller.clone();
        let first = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;
        assert!(first.is_err());
        assert_eq!(fs::read_link(to.join("link")).unwrap(), target);
        if !inaccessible || !rustix::process::geteuid().is_root() {
            let err = fs::metadata(to.join("link")).unwrap_err();
            let expected = if inaccessible {
                io::ErrorKind::PermissionDenied
            } else {
                io::ErrorKind::NotFound
            };
            assert_eq!(err.kind(), expected);
        }

        let retry = move_interrupted(&from, &to, Controller::default(), || {}).await;
        if inaccessible {
            fs::set_permissions(&external, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(retry.unwrap() == OpFlow::Continue);
        assert!(!from.exists());
        assert_eq!(fs::read_link(to.join("link")).unwrap(), target);
    }
}

#[test(compio::test)]
async fn a_moved_link_meets_a_matching_link_whose_target_leads_through_it() {
    for is_dir in [true, false] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("src/item");
        let to = tmp.path().join("dst/item");
        let referent = tmp.path().join("src/via/child/child");
        fs::create_dir_all(referent.parent().unwrap()).unwrap();
        fs::create_dir(to.parent().unwrap()).unwrap();
        if is_dir {
            fs::create_dir(&referent).unwrap();
        } else {
            fs::write(&referent, "original").unwrap();
        }
        let target = Path::new("via/child");
        symlink(target, &from).unwrap();
        symlink(target, &to).unwrap();
        symlink("../src/item", tmp.path().join("dst/via")).unwrap();
        assert!(!is_same_file(&from, &to).unwrap());
        assert!(is_same_file(&to, &referent).unwrap());

        let moved = move_interrupted(&from, &to, Controller::default(), || {}).await;

        assert!(moved.unwrap() == OpFlow::Continue);
        assert!(fs::symlink_metadata(&from).is_err());
        assert_eq!(fs::read_link(&to).unwrap(), target);
        assert!(referent.exists());
    }
}

#[test(compio::test)]
async fn replacing_a_hard_link_to_the_source_completes_a_move_and_separates_a_copy() {
    for moving in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("in/file"), tmp.path().join("out/file"));
        for path in [&from, &to] {
            fs::create_dir(path.parent().unwrap()).unwrap();
        }
        fs::write(&from, "contents").unwrap();
        fs::hard_link(&from, &to).unwrap();
        let inode = fs::metadata(&to).unwrap().ino();

        let result = replacing_context(Controller::default())
            .recursive_copy_or_move(
                [(from.clone(), to.clone())],
                if moving { MOVE } else { Method::Copy },
            )
            .await;

        assert!(result.unwrap() == OpFlow::Continue);
        assert_eq!(fs::metadata(&to).unwrap().ino() == inode, moving);
        assert_eq!(fs::read_to_string(&to).unwrap(), "contents");
        assert_eq!(names(to.parent().unwrap()), ["file"]);
        assert_eq!(from.exists(), !moving);
    }
}

#[test(compio::test)]
async fn hard_links_whose_destinations_are_each_other_do_not_all_go() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir_all(from.join("a")).unwrap();
    fs::create_dir_all(from.join("b")).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(from.join("a/file"), "original").unwrap();
    fs::hard_link(from.join("a/file"), from.join("b/file")).unwrap();
    symlink(from.join("b"), to.join("a")).unwrap();
    symlink(from.join("a"), to.join("b")).unwrap();

    // Exercise the full folder plan and a plan that removes only the two file entries.
    for pairs in [
        vec![(from.clone(), to.clone())],
        vec![
            (from.join("a/file"), to.join("a/file")),
            (from.join("b/file"), to.join("b/file")),
        ],
    ] {
        let moved = replacing_context(Controller::default())
            .recursive_copy_or_move(
                pairs,
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await;
        // Removing the first takes away what the second was to become
        assert!(moved.err().unwrap().to_string().contains("was kept"));
        let left: Vec<_> = ["a/file", "b/file"]
            .iter()
            .filter_map(|file| fs::read_to_string(from.join(file)).ok())
            .collect();
        assert_eq!(left, ["original"]);
        for file in ["a/file", "b/file"] {
            _ = fs::remove_file(from.join(file));
        }
        fs::write(from.join("a/file"), "original").unwrap();
        fs::hard_link(from.join("a/file"), from.join("b/file")).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[ignore = "needs a case-insensitive TMPDIR"]
#[test(compio::test)]
async fn a_file_moved_to_another_spelling_of_its_name_stays() {
    for linked in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("File"), tmp.path().join("file"));
        fs::write(&from, "precious").unwrap();
        assert!(
            to.try_exists().unwrap(),
            "the alias fixture requires a case-insensitive TMPDIR"
        );
        if linked {
            fs::hard_link(&from, tmp.path().join("other")).unwrap();
        }

        let moved = Context::new(Controller::default())
            .on_replace(|_, _| panic!("there is nothing to replace"))
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await;

        assert!(moved.unwrap() == OpFlow::Continue);
        assert_eq!(fs::read_to_string(&from).unwrap(), "precious");
        assert_eq!(names(tmp.path())[0], "File");
    }
}

#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored bind_mount"]
#[test(compio::test)]
async fn a_file_moved_onto_a_bind_mount_of_itself_stays() {
    use std::process::Command;

    let (_tmp, from, to) = fixture();
    assert!(
        Command::new("mount")
            .arg("--bind")
            .args([&from, &to])
            .status()
            .unwrap()
            .success()
    );
    let same = is_same_file(&from, &to).unwrap();
    let moved = move_interrupted(&from, &to, Controller::default(), || {}).await;
    assert!(Command::new("umount").arg(&to).status().unwrap().success());

    assert!(same);
    assert!(moved.unwrap() == OpFlow::Continue);
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_untouched(&to);
}

#[test(compio::test)]
async fn a_link_already_at_the_destination_stays_when_a_move_is_planned_as_copy() {
    let src = tempdir().unwrap();
    let dst = dir_on_another_device(src.path());
    let target = src.path().join("file");
    fs::write(&target, "contents").unwrap();
    let (from, to) = (src.path().join("tree"), dst.path().join("tree"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    symlink(&target, from.join("link")).unwrap();
    let dest_link = to.join("link");
    symlink(&target, &dest_link).unwrap();
    let inode = fs::symlink_metadata(&dest_link).unwrap().ino();

    let moved = replacing_context(Controller::default())
        .recursive_copy_or_move(
            [(from.clone(), to.clone())],
            Method::Move {
                cross_device_copy: true,
            },
        )
        .await;

    assert!(moved.unwrap() == OpFlow::Continue);
    assert_eq!(fs::symlink_metadata(&dest_link).unwrap().ino(), inode);
    assert_eq!(fs::read_link(&dest_link).unwrap(), target);
    assert_eq!(fs::read_link(from.join("link")).unwrap(), target);
}

#[test(compio::test)]
async fn replace_copy_success_writes_new_contents_mode_and_times() {
    let (_tmp, from, to) = fixture();
    fs::set_permissions(&from, fs::Permissions::from_mode(0o751)).unwrap();
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(&from)
        .unwrap()
        .set_modified(mtime)
        .unwrap();

    let mut ctx = replacing_context(Controller::default());
    let flow = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
        .await
        .ok()
        .unwrap();

    assert!(flow == OpFlow::Continue);
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
    let meta = fs::metadata(&to).unwrap();
    assert_eq!(meta.permissions().mode() & 0o7777, 0o751);
    assert_eq!(meta.modified().unwrap(), mtime);
    assert_eq!(names(to.parent().unwrap()), ["a.txt"]);
    assert_eq!(ctx.op_sel.selected, [to]);
}

#[test(compio::test)]
async fn replace_move_success_replaces_destination_and_removes_source() {
    let (_tmp, from, to) = fixture();

    let mut ctx = replacing_context(Controller::default());
    ctx.recursive_copy_or_move(
        [(from.clone(), to.clone())],
        Method::Move {
            cross_device_copy: false,
        },
    )
    .await
    .ok()
    .unwrap();

    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
    assert!(!from.exists());
    assert_eq!(names(to.parent().unwrap()), ["a.txt"]);
}

async fn start_ancestor_merge(
    first: &Path,
    second: &Path,
    dest: &Path,
    reverse: bool,
) -> (Context, Vec<(PathBuf, PathBuf)>, PathBuf) {
    let controller = Controller::default();
    let mut destinations = MoveDestinations::default();
    let pairs = destinations
        .plan(vec![first.to_owned(), second.to_owned()], dest, &controller)
        .await
        .unwrap();
    let numbered = pairs[1].1.clone();
    let (renamed, pending) = super::super::rename_move_items(
        pairs,
        &mut destinations,
        &mut OperationSelection::default(),
        &controller,
        async |from, to| compio::fs::rename(from, to).await,
    )
    .await
    .unwrap();
    assert_eq!(renamed, 1);
    assert_eq!(pending, [(first.to_owned(), dest.join("d"))]);
    let mut context = Context::new(controller)
        .with_renamed(renamed)
        .with_move_destinations(destinations);
    context.reverse_walk = Some(reverse);
    (context, pending, numbered)
}

#[test(compio::test)]
async fn child_moved_to_its_parent_name_survives_the_folder_merge() {
    #[derive(Clone, Copy)]
    enum BeforePublish {
        Finish,
        Cancel,
        OccupyTarget,
    }
    use BeforePublish::*;
    for (reverse, action) in [
        (false, Finish),
        (true, Finish),
        (false, Cancel),
        (true, OccupyTarget),
    ] {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let plain = dest.join("d");
        let first = plain.join("d");
        let second = tmp.path().join("y/d");
        for (dir, content) in [(&first, "first"), (&second, "second")] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("f"), content).unwrap();
        }
        fs::write(first.join("d"), "child").unwrap();

        let (mut context, pending, numbered) =
            start_ancestor_merge(&first, &second, &dest, reverse).await;
        let controller = context.controller.clone();
        context = context.on_progress(move |op, _| {
            if matches!(op.kind, OpKind::PublishStaged) {
                match action {
                    Cancel => controller.cancel(),
                    OccupyTarget => fs::write(&op.to, "other file").unwrap(),
                    Finish => {}
                }
            }
        });
        let result = context
            .recursive_copy_or_move(
                pending,
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await;
        assert_eq!(fs::read(numbered.join("f")).unwrap(), b"second");
        assert!(!second.exists());
        let staged = super::super::unique_paths(&first, &plain, false)
            .nth(1)
            .and_then(|mut spellings| spellings.next())
            .unwrap();
        match action {
            Finish => {
                assert!(result.unwrap() == OpFlow::Continue);
                assert_eq!(fs::read(&first).unwrap(), b"child");
                assert!(!staged.exists());
            }
            Cancel => {
                assert!(result.is_err() && context.controller.is_cancelled());
                assert!(!first.exists());
                assert_eq!(fs::read(&staged).unwrap(), b"child");
            }
            OccupyTarget => {
                let error = result.err().unwrap().to_string();
                let expected = format!(
                    "{}\n{}",
                    fl!("step-publish", name = "d/d", cause = "File exists"),
                    fl!("staged-left-behind", path = staged.display().to_string())
                );
                assert_eq!(error, expected);
                assert_eq!(fs::read(&first).unwrap(), b"other file");
                assert_eq!(fs::read(&staged).unwrap(), b"child");
            }
        }
        assert_eq!(fs::read(plain.join("f")).unwrap(), b"first");
    }
}

#[test(compio::test)]
async fn same_named_folder_merge_into_ancestor_preserves_unread_sources() {
    for (reverse, interrupt) in [(false, false), (true, false), (false, true)] {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let plain = dest.join("d");
        let first = plain.join("d");
        let second = tmp.path().join("y/d");
        let outer = first.join("f");
        let inner = first.join("d/f");
        let directory = first.join("g");
        let incoming = first.join("d/g");
        for (path, content) in [
            (&outer, "outer"),
            (&inner, "inner"),
            (&second.join("f"), "numbered"),
            (&plain.join("f"), "old"),
            (&incoming, "file moving into the old directory path"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fs::create_dir(&directory).unwrap();

        let (mut context, pending, numbered) =
            start_ancestor_merge(&first, &second, &dest, reverse).await;
        let expected_conflict = outer.clone();
        let stop = context.controller.clone();
        context = context.on_replace(move |op, _| {
            assert_eq!(op.from, expected_conflict);
            Box::pin(async { ReplaceResult::Replace(true) })
        });
        if interrupt {
            let directory = directory.clone();
            context = context.on_progress(move |op, _| {
                if matches!(op.kind, OpKind::Rmdir) && op.from == directory {
                    stop.cancel();
                }
            });
        }
        let result = context
            .recursive_copy_or_move(
                pending,
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await;
        assert_eq!(fs::read(numbered.join("f")).unwrap(), b"numbered");
        assert!(plain.join("g").is_dir());
        assert_eq!(fs::read_dir(plain.join("g")).unwrap().count(), 0);
        if interrupt {
            assert!(result.is_err() && context.controller.is_cancelled());
            assert!(directory.is_dir());
            assert_eq!(
                fs::read(incoming).unwrap(),
                b"file moving into the old directory path"
            );
            continue;
        }
        assert!(result.unwrap() == OpFlow::Continue);
        assert_eq!(fs::read(plain.join("f")).unwrap(), b"outer");
        assert_eq!(fs::read(outer).unwrap(), b"inner");
        assert_eq!(
            fs::read(directory).unwrap(),
            b"file moving into the old directory path"
        );
        assert!(!inner.parent().unwrap().exists() && !second.exists());
    }
}

/// Two folders of one item that a linked folder makes one at the destination, as a drive that
/// ignores case does with two spellings of a name.
#[test(compio::test)]
async fn a_file_that_meets_one_of_the_same_operation_is_asked_about_after_replace_all() {
    use ReplaceResult::{KeepBoth, Replace, Skip};

    let numbered = format!("f ({} 1)", fl!("copy_noun"));
    for (moving, another_device, verify) in [
        (false, false, false),
        (false, true, true),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        for answer in [Replace(true), Replace(false), Skip(false), KeepBoth(false)] {
            let tmp = tempdir().unwrap();
            let other = dir_on_another_device(tmp.path());
            let from = tmp.path().join("tree");
            let to = if another_device { &other } else { &tmp }
                .path()
                .join("out");
            for (file, content) in [("0/old", "new"), ("a/f", "first"), ("b/f", "second")] {
                fs::create_dir_all(from.join(file).parent().unwrap()).unwrap();
                fs::write(from.join(file), content).unwrap();
            }
            fs::create_dir_all(to.join("0")).unwrap();
            fs::write(to.join("0/old"), "old").unwrap();
            fs::create_dir(to.join("a")).unwrap();
            symlink("a", to.join("b")).unwrap();

            let asked = Rc::new(RefCell::new(Vec::new()));
            let mut ctx = Context::new(Controller::default())
                .with_verify(verify)
                .on_replace({
                    let asked = asked.clone();
                    move |op, count| {
                        asked.borrow_mut().push((op.from.clone(), count));
                        let first = asked.borrow().len() == 1;
                        Box::pin(async move { if first { Replace(true) } else { answer } })
                    }
                });
            ctx.reverse_walk = Some(false);
            let result = ctx
                .recursive_copy_or_move(
                    [(from.clone(), to.clone())],
                    if moving { MOVE } else { Method::Copy },
                )
                .await;

            let case = format!("{moving} {another_device} {verify} {answer:?}");
            assert_eq!(
                *asked.borrow(),
                [(from.join("0/old"), 1), (from.join("b/f"), 1)],
                "{case}"
            );
            assert_eq!(fs::read(to.join("0/old")).unwrap(), b"new", "{case}");
            let read = |path: PathBuf| fs::read_to_string(path).ok();
            let (first, second) = (Some("first".to_owned()), Some("second".to_owned()));
            let sources = (read(from.join("a/f")), read(from.join("b/f")));
            match answer {
                // Its copy is gone, so the original stays
                Replace(_) => {
                    result.unwrap();
                    assert_eq!(read(to.join("a/f")), second, "{case}");
                    assert_eq!(sources, (first, second.filter(|_| !moving)), "{case}");
                    assert_eq!(from.join("b").exists(), !moving, "{case}");
                }
                Skip(_) => {
                    result.unwrap();
                    assert_eq!(read(to.join("a/f")), first, "{case}");
                    assert_eq!(sources, (first.filter(|_| !moving), second), "{case}");
                }
                _ => {
                    result.unwrap();
                    assert_eq!(read(to.join("a/f")), first, "{case}");
                    assert_eq!(read(to.join("a").join(&numbered)), second, "{case}");
                    assert_eq!(from.exists(), !moving, "{case}");
                }
            }
        }
    }
}

/// The destination of one file is another source of the same move.
#[test(compio::test)]
async fn a_file_that_would_replace_a_source_of_the_same_move_is_asked_about() {
    for reverse in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        for (file, content) in [("a/f", "first"), ("b/f", "second"), ("a/only", "only")] {
            fs::create_dir_all(from.join(file).parent().unwrap()).unwrap();
            fs::write(from.join(file), content).unwrap();
        }
        fs::create_dir(&to).unwrap();
        symlink(from.join("b"), to.join("a")).unwrap();
        let asked = Rc::new(Cell::new(0));
        let count = asked.clone();
        let mut ctx = Context::new(Controller::default()).on_replace(move |_, _| {
            count.set(count.get() + 1);
            Box::pin(async { ReplaceResult::KeepBoth(true) })
        });
        ctx.reverse_walk = Some(reverse);

        ctx.recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await
            .unwrap();

        assert_eq!(asked.get(), 1);
        assert!(!from.join("a").exists());
        assert_eq!(fs::read(to.join("b/f")).unwrap(), b"second");
        assert_eq!(fs::read(to.join("a/only")).unwrap(), b"only");
        let numbered = format!("f ({} 1)", fl!("copy_noun"));
        assert_eq!(fs::read(to.join("a").join(numbered)).unwrap(), b"first");
    }
}

/// `<root>/tree` with nested folders, an empty folder, a relative symlink and a file.
fn make_tree(root: &Path) -> PathBuf {
    let tree = root.join("tree");
    fs::create_dir_all(tree.join("nested/deeper")).unwrap();
    fs::create_dir(tree.join("empty")).unwrap();
    fs::write(tree.join("file.txt"), "top").unwrap();
    fs::write(tree.join("nested/deeper/leaf.txt"), "leaf").unwrap();
    symlink("nested/deeper/leaf.txt", tree.join("link")).unwrap();
    tree
}

/// Every entry of `make_tree`, with symlinks unresolved.
fn assert_tree_complete(tree: &Path) {
    for dir in ["nested", "nested/deeper", "empty"] {
        assert!(tree.join(dir).is_dir(), "{dir} missing in {tree:?}");
    }
    assert_eq!(fs::read_to_string(tree.join("file.txt")).unwrap(), "top");
    assert_eq!(
        fs::read_to_string(tree.join("nested/deeper/leaf.txt")).unwrap(),
        "leaf"
    );
    assert_eq!(
        fs::read_link(tree.join("link")).unwrap(),
        Path::new("nested/deeper/leaf.txt")
    );
    assert_eq!(names(tree), ["empty", "file.txt", "link", "nested"]);
}

#[test(compio::test)]
async fn cross_device_move_copies_and_keeps_source_tree() {
    use std::os::unix::fs::MetadataExt;
    let src_root = tempdir().unwrap();
    let dst_root = dir_on_another_device(src_root.path());
    let from = make_tree(src_root.path());
    let to = dst_root.path().join("tree");

    let mut ctx = Context::new(Controller::default());
    let flow = ctx
        .recursive_copy_or_move(
            [(from.clone(), to.clone())],
            Method::Move {
                cross_device_copy: true,
            },
        )
        .await
        .expect("a cross-device move must not fail, e.g. with 'Directory not empty'");

    assert!(flow == OpFlow::Continue);
    assert_tree_complete(&from);
    assert_tree_complete(&to);
    assert_ne!(
        fs::metadata(from.join("file.txt")).unwrap().ino(),
        fs::metadata(to.join("file.txt")).unwrap().ino()
    );
    assert_eq!(ctx.op_sel.selected, [to]);
    assert!(ctx.op_sel.moved.is_empty());
}

type Seen = Rc<RefCell<Vec<(ProgressSnapshot, f32)>>>;

/// Snapshots the controller holds after every progress report of a copy or move.
fn recording_context(controller: &Controller) -> (Context, Seen) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let report = crate::operation::report_progress(controller.clone());
    let (recorder, probe) = (seen.clone(), controller.clone());
    let ctx = Context::new(controller.clone()).on_progress(move |op, progress| {
        report(op, progress);
        recorder
            .borrow_mut()
            .push((probe.snapshot(), probe.progress()));
    });
    (ctx, seen)
}

/// `<root>/mixed`: one big file among many small ones, in nested folders, with an empty
/// file, an empty folder and a symlink. Returns the folder and the bytes of all files.
fn make_mixed(root: &Path) -> (PathBuf, u64) {
    let dir = root.join("mixed");
    fs::create_dir_all(dir.join("small/deeper")).unwrap();
    fs::create_dir(dir.join("empty-dir")).unwrap();
    fs::write(dir.join("big.bin"), vec![7u8; 3 * BIG + 12345]).unwrap();
    fs::write(dir.join("empty.txt"), "").unwrap();
    let mut total = 3 * BIG as u64 + 12345;
    for n in 0..40 {
        let len = 1 + n * 3;
        let sub = if n % 2 == 0 { "small" } else { "small/deeper" };
        fs::write(dir.join(sub).join(format!("{n}.txt")), vec![b's'; len]).unwrap();
        total += len as u64;
    }
    symlink("big.bin", dir.join("link")).unwrap();
    (dir, total)
}

fn assert_byte_accurate(
    seen: &[(ProgressSnapshot, f32)],
    total_bytes: u64,
    files: u64,
    dest: &Path,
) {
    assert!(!seen.is_empty());
    let mut last = (0, 0, 0.0f32);
    for (snapshot, fraction) in seen {
        assert_eq!(snapshot.total_bytes, Some(total_bytes));
        assert_eq!(snapshot.total_files, Some(files));
        assert!(snapshot.bytes_done <= total_bytes);
        assert!(snapshot.files_done <= files);
        assert!(snapshot.bytes_done >= last.0, "bytes went back");
        assert!(snapshot.files_done >= last.1, "files went back");
        assert!(*fraction >= last.2, "fraction went back");
        // The fraction is the share of bytes, not of files
        let expected = snapshot.bytes_done as f32 / total_bytes as f32;
        assert!(
            (fraction - expected).abs() < 1e-6,
            "{fraction} vs {expected}"
        );
        assert!(snapshot.current_path.is_some());
        last = (snapshot.bytes_done, snapshot.files_done, *fraction);
    }
    let (end, fraction) = seen.last().unwrap();
    assert_eq!(end.bytes_done, total_bytes);
    assert_eq!(end.files_done, files);
    assert_eq!(*fraction, 1.0);
    assert!(dest.exists());
}

/// The big file is copied in many chunks, each reported on its own, so bytes move in many
/// small steps while only a file or two are done.
fn assert_big_file_moves_the_fraction(seen: &[(ProgressSnapshot, f32)], total_bytes: u64) {
    let mut inside = std::collections::BTreeSet::new();
    for (snapshot, _) in seen {
        if snapshot.bytes_done > 0 && snapshot.bytes_done < total_bytes {
            inside.insert(snapshot.bytes_done);
        }
    }
    assert!(
        inside.len() >= 20,
        "only {} distinct byte counts were reported",
        inside.len()
    );
}

const MIXED_FILES: u64 = 43; // big, empty, 40 small and the link

#[test(compio::test)]
async fn copy_reports_bytes_monotonically_and_ends_at_the_total() {
    let tmp = tempdir().unwrap();
    let (from, total) = make_mixed(tmp.path());
    let to = tmp.path().join("copy");
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);

    ctx.recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
        .await
        .ok()
        .unwrap();

    let seen = seen.borrow();
    assert_byte_accurate(&seen, total, MIXED_FILES, &to);
    assert_big_file_moves_the_fraction(&seen, total);
    assert_eq!(fs::read(to.join("big.bin")).unwrap().len(), 3 * BIG + 12345);
    assert_eq!(controller.snapshot().bytes_done, total);
}

/// The totals are those of a copy without verification, and beside them every file with content
/// is compared from its start to its end.
#[test(compio::test)]
async fn verification_reports_its_own_growing_amount_for_each_file() {
    for verify in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, total) = make_mixed(tmp.path());
        let to = tmp.path().join("copy");
        let controller = Controller::default();
        let (ctx, seen) = recording_context(&controller);

        ctx.with_verify(verify)
            .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
            .await
            .ok()
            .unwrap();

        let seen = seen.borrow();
        assert_byte_accurate(&seen, total, MIXED_FILES, &to);
        let mut amounts: HashMap<PathBuf, Vec<u64>> = HashMap::new();
        for (snapshot, _) in seen.iter() {
            if let Some(verifying) = snapshot.verifying {
                let file = snapshot.current_path.clone().unwrap();
                assert_eq!(verifying.total_bytes, fs::metadata(&file).unwrap().len());
                amounts.entry(file).or_default().push(verifying.bytes_done);
            }
        }
        // All but the empty file and the link
        assert_eq!(amounts.len(), if verify { 41 } else { 0 });
        for (file, amounts) in &amounts {
            assert!(amounts.is_sorted_by(|a, b| a < b), "{amounts:?}");
            assert_eq!(*amounts.last().unwrap(), fs::metadata(file).unwrap().len());
        }
        if verify {
            assert!(amounts[&from.join("big.bin")].len() > 1);
        }
        assert_eq!(controller.snapshot().verifying, None);
    }
}

#[test(compio::test)]
async fn same_device_move_reports_every_file_by_size() {
    let tmp = tempdir().unwrap();
    let (from, total) = make_mixed(tmp.path());
    let to = tmp.path().join("moved");
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);

    ctx.recursive_copy_or_move(
        [(from.clone(), to.clone())],
        Method::Move {
            cross_device_copy: true,
        },
    )
    .await
    .ok()
    .unwrap();

    assert!(!from.exists());
    assert_byte_accurate(&seen.borrow(), total, MIXED_FILES, &to);
}

#[test(compio::test)]
async fn cross_device_move_reports_bytes_copied() {
    let src_root = tempdir().unwrap();
    let dst_root = dir_on_another_device(src_root.path());
    let (from, total) = make_mixed(src_root.path());
    let to = dst_root.path().join("mixed");
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);

    ctx.recursive_copy_or_move(
        [(from.clone(), to.clone())],
        Method::Move {
            cross_device_copy: true,
        },
    )
    .await
    .ok()
    .unwrap();

    let seen = seen.borrow();
    assert_byte_accurate(&seen, total, MIXED_FILES, &to);
    assert_big_file_moves_the_fraction(&seen, total);
    assert!(from.exists(), "a cross-device move keeps the source");
}

#[test(compio::test)]
async fn single_file_copy_and_move_report_its_size() {
    for method in [
        Method::Copy,
        Method::Move {
            cross_device_copy: false,
        },
    ] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("one.bin");
        fs::write(&from, vec![1u8; 2 * BIG + 1]).unwrap();
        let to = tmp.path().join("two.bin");
        let controller = Controller::default();
        let (mut ctx, seen) = recording_context(&controller);

        ctx.recursive_copy_or_move([(from, to.clone())], method)
            .await
            .ok()
            .unwrap();

        assert_byte_accurate(&seen.borrow(), 2 * BIG as u64 + 1, 1, &to);
    }
}

#[test(compio::test)]
async fn several_items_share_one_total() {
    let tmp = tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.bin"), tmp.path().join("b.bin"));
    fs::write(&a, vec![1u8; 10 * BIG]).unwrap();
    fs::write(&b, vec![2u8; 10]).unwrap();
    let dst = tmp.path().join("dst");
    fs::create_dir(&dst).unwrap();
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);

    ctx.recursive_copy_or_move(
        [(a, dst.join("a.bin")), (b, dst.join("b.bin"))],
        Method::Copy,
    )
    .await
    .ok()
    .unwrap();

    let seen = seen.borrow();
    assert_byte_accurate(&seen, 10 * BIG as u64 + 10, 2, &dst);
    // The first, huge file is half the work of the whole operation long before the second
    // file starts, whatever the number of files.
    assert!(seen.iter().any(|(s, f)| s.files_done == 0 && *f > 0.4));
}

#[test(compio::test)]
async fn skipped_files_still_finish_the_totals() {
    let (_tmp, from, to) = fixture();
    let controller = Controller::default();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let report = crate::operation::report_progress(controller.clone());
    let (recorder, probe) = (seen.clone(), controller.clone());
    let mut ctx = Context::new(controller.clone())
        .on_replace(|_, _| Box::pin(async { ReplaceResult::Skip(false) }))
        .on_progress(move |op, progress| {
            report(op, progress);
            recorder
                .borrow_mut()
                .push((probe.snapshot(), probe.progress()));
        });

    ctx.recursive_copy_or_move([(from, to.clone())], Method::Copy)
        .await
        .ok()
        .unwrap();

    assert_byte_accurate(&seen.borrow(), BIG as u64, 1, &to);
    assert_eq!(fs::read_to_string(&to).unwrap(), "old");
}

#[test(compio::test)]
async fn only_empty_files_and_folders_have_a_zero_total_and_a_file_count_fraction() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("hollow");
    fs::create_dir_all(from.join("inner")).unwrap();
    for name in ["a", "b", "inner/c"] {
        fs::write(from.join(name), "").unwrap();
    }
    let to = tmp.path().join("copy");
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);

    ctx.recursive_copy_or_move([(from, to)], Method::Copy)
        .await
        .ok()
        .unwrap();

    let seen = seen.borrow();
    let mut last = 0.0;
    for (snapshot, fraction) in seen.iter() {
        assert_eq!(snapshot.total_bytes, Some(0));
        assert_eq!(snapshot.bytes_done, 0);
        assert_eq!(snapshot.total_files, Some(3));
        assert!(*fraction >= last && *fraction <= 1.0);
        last = *fraction;
    }
    assert_eq!(seen.last().unwrap().0.files_done, 3);
    assert!(
        last > 0.5,
        "the fraction must still advance with files: {last}"
    );
}

#[test(compio::test)]
async fn folder_without_files_has_known_zero_totals() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("dir");
    fs::create_dir(&from).unwrap();
    let controller = Controller::default();
    let (mut ctx, seen) = recording_context(&controller);
    ctx.recursive_copy_or_move([(from, tmp.path().join("out"))], Method::Copy)
        .await
        .ok()
        .unwrap();
    let seen = seen.borrow();
    assert!(!seen.is_empty());
    assert!(
        seen.iter()
            .all(|(s, _)| s.total_bytes == Some(0) && s.total_files == Some(0))
    );
}

/// Move `from` to `to`, running `before_removal` once the destination is written and the
/// removal of the source is next.
async fn move_interrupted(
    from: &Path,
    to: &Path,
    controller: Controller,
    before_removal: impl Fn() + 'static,
) -> Result<OpFlow, OperationError> {
    replacing_context(controller)
        .on_progress(move |op, _| {
            if op.is_cleanup {
                before_removal();
            }
        })
        .recursive_copy_or_move(
            [(from.to_path_buf(), to.to_path_buf())],
            Method::Move {
                cross_device_copy: false,
            },
        )
        .await
}

#[test(compio::test)]
async fn move_cancelled_before_removal_keeps_source_and_can_be_retried() {
    let tmp = tempdir().unwrap();
    let from = make_tree(tmp.path());
    symlink("../link", from.join("nested/outer")).unwrap();
    symlink("deeper", from.join("nested/dir-link")).unwrap();
    symlink("missing", from.join("nested/dangling")).unwrap();
    symlink("loop", from.join("nested/loop")).unwrap();
    symlink("loop/leaf", from.join("nested/cyclic")).unwrap();
    let overlong_target = "x".repeat(256);
    symlink(&overlong_target, from.join("nested/overlong")).unwrap();
    let to = tmp.path().join("moved");
    let controller = Controller::default();
    let cancel = controller.clone();

    let probe = controller.clone();
    let result = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;

    assert!(result.is_err());
    assert!(probe.is_cancelled(), "reported as cancelled, not as failed");
    for tree in [&from, &to] {
        assert_tree_complete(tree);
        assert_eq!(
            fs::read_link(tree.join("nested/outer")).unwrap(),
            Path::new("../link")
        );
        assert_eq!(
            fs::read_to_string(tree.join("nested/outer")).unwrap(),
            "leaf"
        );
        assert_eq!(
            fs::metadata(tree.join("nested/cyclic"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ELOOP)
        );
        assert_eq!(
            fs::metadata(tree.join("nested/overlong"))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENAMETOOLONG)
        );
    }

    let retry = move_interrupted(&from, &to, Controller::default(), || {}).await;
    assert!(retry.is_ok_and(|flow| flow == OpFlow::Continue));
    assert!(!from.exists());
    assert_tree_complete(&to);
    assert_eq!(
        fs::read_link(to.join("nested/outer")).unwrap(),
        Path::new("../link")
    );
    assert_eq!(fs::read_to_string(to.join("nested/outer")).unwrap(), "leaf");
    assert_eq!(names(tmp.path()), ["moved"]);
    assert_eq!(names(&to.join("empty")), Vec::<String>::new());
    assert_eq!(
        names(&to.join("nested")),
        [
            "cyclic", "dangling", "deeper", "dir-link", "loop", "outer", "overlong"
        ]
    );
    assert_eq!(
        fs::read_link(to.join("nested/dir-link")).unwrap(),
        Path::new("deeper")
    );
    assert_eq!(
        fs::read_link(to.join("nested/dangling")).unwrap(),
        Path::new("missing")
    );
    assert_eq!(
        fs::read_link(to.join("nested/loop")).unwrap(),
        Path::new("loop")
    );
    assert_eq!(
        fs::read_link(to.join("nested/cyclic")).unwrap(),
        Path::new("loop/leaf")
    );
    assert_eq!(
        fs::read_link(to.join("nested/overlong")).unwrap(),
        Path::new(&overlong_target)
    );
    assert_eq!(names(&to.join("nested/deeper")), ["leaf.txt"]);
}

#[test(compio::test)]
async fn move_retry_finishes_an_ancestor_merge_with_a_link_into_the_source() {
    for reverse in [false, true] {
        for keep_dir in [false, true] {
            let tmp = tempdir().unwrap();
            let to = tmp.path().join("out/d");
            let from = to.join("d");
            fs::create_dir_all(&from).unwrap();
            if keep_dir {
                // Moving this child onto its parent makes the parent part of the output.
                fs::create_dir(from.join("d")).unwrap();
            }
            let target = Path::new("d/missing");
            symlink(target, from.join("link")).unwrap();
            let controller = Controller::default();
            let cancel = controller.clone();
            let first =
                move_interrupted(&from, &to, controller.clone(), move || cancel.cancel()).await;
            assert!(first.is_err() && controller.is_cancelled());
            assert_eq!(fs::read_link(from.join("link")).unwrap(), target);
            let published = fs::symlink_metadata(to.join("link")).unwrap().ino();

            let mut retry = replacing_context(Controller::default());
            retry.reverse_walk = Some(reverse);
            let result = retry
                .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
                .await;
            assert!(result.unwrap() == OpFlow::Continue);
            assert_eq!(retry.op_sel.moved, [(from.clone(), to.clone())]);
            if keep_dir {
                assert!(names(&from).is_empty());
                assert_eq!(names(&to), ["d", "link"]);
            } else {
                assert_eq!(names(&to), ["link"]);
            }
            assert_eq!(fs::read_link(to.join("link")).unwrap(), target);
            assert_eq!(
                fs::symlink_metadata(to.join("link")).unwrap().ino(),
                published
            );
        }
    }
}

#[test(compio::test)]
async fn move_retry_to_a_fresh_destination_preserves_the_first_tree() {
    let tmp = tempdir().unwrap();
    let from = make_tree(tmp.path());
    let first = tmp.path().join("first");
    let controller = Controller::default();
    let cancel = controller.clone();
    let result = move_interrupted(&from, &first, controller.clone(), move || cancel.cancel()).await;
    assert!(result.is_err() && controller.is_cancelled());
    assert_tree_complete(&first);

    let second = tmp.path().join("second");
    let result = move_interrupted(&from, &second, Controller::default(), || {}).await;
    assert!(result.unwrap() == OpFlow::Continue);
    assert_eq!(names(tmp.path()), ["first", "second"]);
    assert_tree_complete(&first);
    assert_tree_complete(&second);
}

#[test(compio::test)]
async fn move_retry_can_resolve_through_a_surviving_hard_link_to_the_source_symlink() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("src/tree"), tmp.path().join("dst/tree"));
    fs::create_dir_all(&from).unwrap();
    fs::create_dir(to.parent().unwrap()).unwrap();
    fs::write(tmp.path().join("src/x"), "source target").unwrap();
    fs::write(tmp.path().join("x"), "destination target").unwrap();
    symlink("../x", from.join("item")).unwrap();
    let survivor = tmp.path().join("dst/x");
    fs::hard_link(from.join("item"), &survivor).unwrap();
    assert_eq!(fs::read_link(&survivor).unwrap(), Path::new("../x"));
    assert_eq!(
        fs::symlink_metadata(&survivor).unwrap().ino(),
        fs::symlink_metadata(from.join("item")).unwrap().ino()
    );

    let controller = Controller::default();
    let cancel = controller.clone();
    let first = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;
    assert!(first.is_err());
    assert_eq!(
        fs::read_to_string(from.join("item")).unwrap(),
        "source target"
    );
    assert_eq!(
        fs::read_to_string(to.join("item")).unwrap(),
        "destination target"
    );

    let retry = move_interrupted(&from, &to, Controller::default(), || {}).await;

    assert!(retry.is_ok_and(|flow| flow == OpFlow::Continue));
    assert!(!from.exists());
    assert_eq!(fs::read_link(to.join("item")).unwrap(), Path::new("../x"));
    assert_eq!(
        fs::read_to_string(to.join("item")).unwrap(),
        "destination target"
    );
    assert_eq!(fs::read_to_string(&survivor).unwrap(), "destination target");
    assert_eq!(names(&to), ["item"]);
}

#[test(compio::test)]
async fn move_retry_keeps_a_file_that_replaced_the_source() {
    let (tmp, from, to) = fixture();
    let controller = Controller::default();
    let cancel = controller.clone();
    let first = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;
    assert!(first.is_err());
    assert_eq!(
        fs::metadata(&from).unwrap().ino(),
        fs::metadata(&to).unwrap().ino()
    );

    let (source, other) = (from.clone(), tmp.path().join("other"));
    let retry = move_interrupted(&from, &to, Controller::default(), move || {
        fs::write(&other, "newer").unwrap();
        fs::rename(&other, &source).unwrap();
    })
    .await;

    assert!(retry.err().unwrap().to_string().contains("was kept"));
    assert_eq!(fs::read_to_string(&from).unwrap(), "newer");
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
}

#[test(compio::test)]
async fn move_retry_keeps_source_and_destination_after_a_swap_during_replace() {
    for apply_to_all in [false, true] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("source");
        let out = tmp.path().join("out");
        let to = out.join("destination");
        fs::create_dir(&out).unwrap();
        fs::write(&from, "original").unwrap();
        fs::hard_link(&from, &to).unwrap();
        let mut pairs = Vec::new();
        if apply_to_all {
            let first = tmp.path().join("first");
            let first_to = out.join("first-destination");
            fs::write(&first, "first").unwrap();
            fs::hard_link(&first, &first_to).unwrap();
            pairs.push((first, first_to));
        }
        pairs.push((from.clone(), to.clone()));
        let replacement = tmp.path().join("replacement");
        fs::write(&replacement, "new source").unwrap();
        let source = from.clone();
        let mut ctx = Context::new(Controller::default()).on_replace(move |_, _| {
            fs::rename(&replacement, &source).unwrap();
            Box::pin(async move { ReplaceResult::Replace(apply_to_all) })
        });

        let retry = ctx.recursive_copy_or_move(pairs, MOVE).await;

        let expected = fl!(
            "step-source-kept",
            name = from.file_name().unwrap().to_string_lossy(),
            reason = fl!("source-kept-destination-changed")
        );
        assert_eq!(retry.err().unwrap().to_string(), expected);
        assert_eq!(fs::read_to_string(&from).unwrap(), "new source");
        assert_eq!(fs::read_to_string(&to).unwrap(), "original");
    }
}

#[test(compio::test)]
async fn move_retries_many_hard_links_through_a_shared_parent() {
    let tmp = tempdir().unwrap();
    let archive = tmp.path().join("archive");
    fs::create_dir(&archive).unwrap();
    let mut pairs = Vec::new();
    for i in 0..1000 {
        let name = format!("{i:04}");
        let from = tmp.path().join(&name);
        let to = archive.join(&name);
        fs::write(&from, name).unwrap();
        fs::hard_link(&from, &to).unwrap();
        pairs.push((from, to));
    }
    let prompts = Rc::new(Cell::new(0));
    let seen = Rc::clone(&prompts);
    let mut ctx = Context::new(Controller::default()).on_replace(move |_, _| {
        seen.set(seen.get() + 1);
        Box::pin(async { ReplaceResult::Replace(true) })
    });

    let retry = ctx.recursive_copy_or_move(pairs, MOVE).await;

    assert!(retry.is_ok_and(|flow| flow == OpFlow::Continue));
    assert_eq!(prompts.get(), 1);
    assert_eq!(names(tmp.path()), ["archive"]);
    let entries = names(&archive);
    assert_eq!(entries.len(), 1000);
    for name in entries {
        assert_eq!(fs::read_to_string(archive.join(&name)).unwrap(), name);
    }
}

#[test(compio::test)]
async fn move_retry_keeps_a_source_whose_folder_became_the_destination() {
    for during_replace in [true, false] {
        let tmp = tempdir().unwrap();
        let inbox = tmp.path().join("inbox");
        let done = tmp.path().join("done");
        let alias = tmp.path().join("alias");
        fs::create_dir(&inbox).unwrap();
        fs::create_dir(&done).unwrap();
        symlink(&inbox, &alias).unwrap();
        let to = done.join("file");
        fs::write(inbox.join("file"), "original").unwrap();
        fs::hard_link(inbox.join("file"), &to).unwrap();

        let from = alias.join("file");
        let retarget = move || {
            fs::remove_file(&alias).unwrap();
            symlink(&done, &alias).unwrap();
        };
        let mut ctx = replacing_context(Controller::default());
        if during_replace {
            ctx = ctx.on_replace(move |_, _| {
                retarget();
                Box::pin(async { ReplaceResult::Replace(false) })
            });
        } else {
            ctx = ctx.on_progress(move |op, _| {
                if op.is_cleanup {
                    retarget();
                }
            });
        }
        let retry = ctx.recursive_copy_or_move([(from, to.clone())], MOVE).await;

        assert!(retry.unwrap() == OpFlow::Continue);
        assert_eq!(fs::read_to_string(inbox.join("file")).unwrap(), "original");
        assert_eq!(fs::read_to_string(to).unwrap(), "original");
    }
}

#[test(compio::test)]
async fn move_retry_accepts_distinct_ancestor_without_listing() {
    let tmp = tempdir().unwrap();
    let shared = tmp.path().join("shared");
    let from = shared.join("Incoming");
    let archive = shared.join("Archive");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir(&archive).unwrap();
    fs::write(from.join("file"), "original").unwrap();
    let alternate = shared.join("archive");
    let case_folded = alternate.is_dir();
    let to = if case_folded { alternate } else { archive }.join("Incoming");
    let controller = Controller::default();
    let cancel = controller.clone();
    let first = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;
    assert!(first.is_err());
    assert!(is_same_file(&from.join("file"), &to.join("file")).unwrap());

    fs::set_permissions(&shared, fs::Permissions::from_mode(0o300)).unwrap();
    if !rustix::process::geteuid().is_root() {
        assert_eq!(
            fs::read_dir(&shared).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    let retry = move_interrupted(&from, &to, Controller::default(), || {}).await;
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(retry.is_ok_and(|flow| flow == OpFlow::Continue));
    assert!(!from.exists());
    assert_eq!(fs::read_to_string(to.join("file")).unwrap(), "original");
    assert_eq!(names(&to), ["file"]);
}

#[test(compio::test)]
async fn move_retry_reuses_a_symlink_with_an_inaccessible_target() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("src");
    let to = tmp.path().join("dst");
    let external = tmp.path().join("external");
    let target = external.join("file");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&external).unwrap();
    fs::write(&target, "external contents").unwrap();
    symlink(&target, from.join("link")).unwrap();

    let controller = Controller::default();
    let cancel = controller.clone();
    let first = move_interrupted(&from, &to, controller, move || cancel.cancel()).await;
    assert!(first.is_err());
    let inode = fs::symlink_metadata(to.join("link")).unwrap().ino();
    fs::set_permissions(&external, fs::Permissions::from_mode(0o000)).unwrap();
    if !rustix::process::geteuid().is_root() {
        assert_eq!(
            fs::metadata(to.join("link")).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    let retry = move_interrupted(&from, &to, Controller::default(), || {}).await;
    fs::set_permissions(&external, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(retry.is_ok_and(|flow| flow == OpFlow::Continue));
    assert!(!from.exists());
    assert_eq!(fs::symlink_metadata(to.join("link")).unwrap().ino(), inode);
    assert_eq!(fs::read_link(to.join("link")).unwrap(), target);
    assert_eq!(names(&to), ["link"]);
}

#[test(compio::test)]
async fn move_keeps_a_file_that_replaced_the_source() {
    let (tmp, from, to) = fixture();
    let (source, other) = (from.clone(), tmp.path().join("other"));

    let result = move_interrupted(&from, &to, Controller::default(), move || {
        fs::write(&other, "newer").unwrap();
        fs::rename(&other, &source).unwrap();
    })
    .await;

    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&from).unwrap(), "newer");
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
}

#[test(compio::test)]
async fn move_keeps_a_symlink_pointed_elsewhere_since_it_was_listed() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("link"), tmp.path().join("moved"));
    symlink("first", &from).unwrap();
    let source = from.clone();

    let mut ctx = Context::new(Controller::default()).on_progress(move |op, _| {
        if !op.is_cleanup && fs::read_link(&source).unwrap() == Path::new("first") {
            fs::remove_file(&source).unwrap();
            symlink("second", &source).unwrap();
        }
    });
    let result = ctx
        .recursive_copy_or_move(
            [(from.clone(), to.clone())],
            Method::Move {
                cross_device_copy: false,
            },
        )
        .await;

    assert!(result.is_err());
    assert_eq!(fs::read_link(&from).unwrap(), Path::new("second"));
}

#[test(compio::test)]
async fn move_by_copying_removes_only_a_source_not_written_to_since() {
    use std::io::Write;
    let src_root = tempdir().unwrap();
    let dst_root = dir_on_another_device(src_root.path());
    for written in [false, true] {
        let from = src_root.path().join("a.txt");
        let to = dst_root.path().join(format!("{written}.txt"));
        fs::write(&from, "copied").unwrap();
        let source = from.clone();

        let result = move_interrupted(&from, &to, Controller::default(), move || {
            if written {
                let mut file = fs::File::options().append(true).open(&source).unwrap();
                file.write_all(b", then more").unwrap();
            }
        })
        .await;

        assert_eq!(result.is_err(), written);
        assert_eq!(fs::read_to_string(&to).unwrap(), "copied");
        if written {
            assert_eq!(fs::read_to_string(&from).unwrap(), "copied, then more");
        } else {
            assert!(!from.exists());
        }
    }
}

#[test(compio::test)]
async fn move_cancelled_between_removals_keeps_the_rest() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("dir"), tmp.path().join("moved"));
    fs::create_dir(&from).unwrap();
    fs::write(from.join("a"), "a").unwrap();
    fs::write(from.join("b"), "b").unwrap();
    let controller = Controller::default();
    let (cancel, removals) = (controller.clone(), Cell::new(0));

    // Nothing but the removal rule looks at a cancel this late in a later removal
    let result = move_interrupted(&from, &to, controller, move || {
        removals.set(removals.get() + 1);
        if removals.get() == 2 {
            cancel.cancel();
        }
    })
    .await;

    assert!(result.is_err());
    assert_eq!(names(&from).len(), 1);
    assert_eq!(names(&to), ["a", "b"]);
}

#[test(compio::test)]
async fn move_keeps_the_source_when_the_destination_is_not_saved() {
    let tmp = tempdir().unwrap();
    let from = make_tree(tmp.path());
    let to = tmp.path().join("moved");
    let mut ctx = Context::new(Controller::default());
    ctx.fail_sync = true;

    let result = ctx
        .recursive_copy_or_move(
            [(from.clone(), to.clone())],
            Method::Move {
                cross_device_copy: false,
            },
        )
        .await;

    assert!(result.is_err());
    assert_tree_complete(&from);
    assert_tree_complete(&to);
}

#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn move_saves_the_gio_copy_before_removing_the_source() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    let bytes = b"move through GIO";
    fs::write(&from, bytes).unwrap();

    let mut ctx = Context::new(Controller::default());
    ctx.force_gio_copy = true;
    // Match only the file, so saving its parent directory cannot trigger the failure.
    let gone = Disconnect::at(Stage::Save, &to);
    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;
    assert!(
        result.is_err(),
        "move ignored the destination file's save failure"
    );
    assert!(gone.happened());
    assert_eq!(fs::read(&from).unwrap(), bytes);
    assert_eq!(fs::read(&to).unwrap(), bytes);
    drop(gone);

    let mut retry = replacing_context(Controller::default());
    retry.force_gio_copy = true;
    let flow = retry
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .unwrap();
    assert!(matches!(flow, OpFlow::Continue));
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), bytes);
}

#[cfg(feature = "gvfs")]
#[test(compio::test)]
async fn verified_gio_move_reports_a_destination_save_failure() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    let bytes = b"verified move through GIO";
    fs::write(&from, bytes).unwrap();
    fs::write(&to, b"old").unwrap();

    let mut ctx = replacing_context(Controller::default()).with_verify(true);
    ctx.force_gio_copy = true;
    ctx.fail_sync = true;
    let result = ctx
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    let message = result
        .err()
        .expect("saving the copy should fail")
        .to_string();
    let expected = fl!(
        "step-save",
        name = "from",
        cause = "No space left on device"
    );
    assert_eq!(message, expected);
    assert_eq!(fs::read(&from).unwrap(), bytes);
    assert_eq!(fs::read(&to).unwrap(), b"old");

    let mut retry = replacing_context(Controller::default()).with_verify(true);
    retry.force_gio_copy = true;
    let flow = retry
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .unwrap();
    assert!(matches!(flow, OpFlow::Continue));
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), bytes);
}

#[test(compio::test)]
async fn move_keeps_a_source_replaced_between_stamp_and_link() {
    for (kind, symlinked) in [("file", false), ("symlink", true)] {
        let tmp = tempdir().unwrap();
        let [from, to, replacement] =
            ["from", "to", "replacement"].map(|name| tmp.path().join(name));
        for (path, content) in [(&from, "original"), (&replacement, "new")] {
            if symlinked {
                symlink(content, path).unwrap();
            } else {
                fs::write(path, content).unwrap();
            }
        }
        let replacement_stamp = SourceStamp::of(&replacement).unwrap();
        let mut ctx = Context::new(Controller::default());
        let source = from.clone();
        ctx.between_source_stamp_and_link =
            Some(Box::new(move || fs::rename(&replacement, &source).unwrap()));

        let result = ctx.recursive_copy_or_move([(from.clone(), to)], MOVE).await;

        let error = result
            .err()
            .unwrap_or_else(|| panic!("{kind} move succeeded after the source was replaced"));
        assert!(
            error.to_string().contains("was kept"),
            "{kind} move failed unexpectedly: {error}"
        );
        assert_eq!(SourceStamp::of(&from).unwrap(), replacement_stamp);
        if symlinked {
            assert_eq!(fs::read_link(&from).unwrap(), Path::new("new"));
        } else {
            assert_eq!(fs::read_to_string(&from).unwrap(), "new");
        }
    }
}

#[test(compio::test)]
async fn move_keeps_a_source_replaced_while_its_link_was_made() {
    for symlinked in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        let other = tmp.path().join("other");
        for (path, data) in [(&from, "first"), (&other, "second")] {
            if symlinked {
                symlink(data, path).unwrap();
            } else {
                fs::write(path, data).unwrap();
            }
        }
        let read = |path: &Path| {
            if symlinked {
                fs::read_link(path).unwrap().into_os_string()
            } else {
                fs::read_to_string(path).unwrap().into()
            }
        };
        let mut ctx = Context::new(Controller::default());
        let source = from.clone();
        ctx.after_link = Some(Box::new(move || fs::rename(&other, &source).unwrap()));

        let result = ctx
            .recursive_copy_or_move(
                [(from.clone(), to.clone())],
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await;

        assert!(result.is_err(), "symlinked: {symlinked}");
        assert_eq!(read(&from), "second");
        assert_eq!(read(&to), "first");
    }
}

#[test(compio::test)]
async fn a_source_written_to_while_copied_does_not_match_its_commit() {
    use std::io::Write;
    let (_tmp, from, to) = fixture();
    let (mut op, progress) = lone_move(&from, &to);
    let source = from.clone();
    let mut ctx = Context::new(Controller::default()).on_progress(move |_, progress| {
        // Reported once with nothing copied yet, after the files are opened
        if progress.current_bytes == 0 {
            let mut file = fs::File::options().append(true).open(&source).unwrap();
            file.write_all(b"more").unwrap();
        }
    });

    op.run_inner_copy(&mut ctx, progress, Some(true))
        .await
        .unwrap();

    let commit = op.skipped.commit.get();
    assert!(matches!(commit, Commit::Copied(_)));
    let now = SourceStamp::of(&from).unwrap();
    assert!(!may_remove_source(false, commit, now, None));
}

/// `fixture` with the destination on another device, so that a move has to copy. The second
/// element is the existing file there.
fn across_devices() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PathBuf) {
    let (tmp, from, _) = fixture();
    let dst = dir_on_another_device(&from);
    let to = dst.path().join("a.txt");
    fs::write(&to, "old").unwrap();
    (tmp, dst, from, to)
}

fn verifying_context(controller: Controller) -> Context {
    replacing_context(controller).with_verify(true)
}

/// One byte differs, with the size and time unchanged: only the content tells. Moving to a
/// new name, and over an existing file.
#[test(compio::test)]
async fn a_changed_destination_fails_verification_and_keeps_the_move_source() {
    for replacing in [false, true] {
        let (_tmp, dst, from, to) = across_devices();
        if !replacing {
            fs::remove_file(&to).unwrap();
        }

        let tamper = Tamper::in_dir(dst.path(), flip_a_byte);
        let mut ctx = verifying_context(Controller::default());
        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await;
        drop(tamper);

        let message = result.map(|_| ()).unwrap_err().to_string();
        assert!(message.contains("Verification failed"), "{message}");
        assert!(message.contains("a.txt"), "{message}");
        assert!(!message.contains(&to.display().to_string()), "{message}");
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
        assert_eq!(ctx.op_sel.verified, 0);
        // The bad copy is gone, and what was there before stays
        if replacing {
            assert_untouched(&to);
        } else {
            assert!(names(dst.path()).is_empty());
        }

        // Running it again finishes the move
        let mut ctx = verifying_context(Controller::default());
        ctx.recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await
            .ok()
            .unwrap();
        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
        assert_eq!(names(dst.path()), ["a.txt"]);
        assert_eq!(ctx.op_sel.verified, 1);
    }
}

/// No source of the move is removed, including those whose copies passed.
#[test(compio::test)]
async fn one_changed_destination_keeps_every_source_of_the_move() {
    let (tmp, dst, ..) = across_devices();
    let (from, to) = (make_tree(tmp.path()), dst.path().join("tree"));
    let _tamper = Tamper::in_dir(&to, |copy| {
        if copy.ends_with("nested/deeper/leaf.txt") {
            fs::write(copy, "changed").unwrap();
        }
    });

    let result = verifying_context(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    assert!(result.is_err());
    assert_tree_complete(&from);
    assert!(!to.join("nested/deeper/leaf.txt").exists());
}

/// Changed after it passed, while it waits for the removal of the source.
#[test(compio::test)]
async fn a_destination_changed_after_verification_keeps_the_move_source() {
    let (_tmp, _dst, from, to) = across_devices();
    let copy = to.clone();

    let result = verifying_context(Controller::default())
        .on_progress(move |op, _| {
            if op.is_cleanup {
                fs::write(&copy, "newer").unwrap();
            }
        })
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    assert!(result.is_err());
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_eq!(fs::read_to_string(&to).unwrap(), "newer");
}

/// The removal checks the name the copy ended up under, not the one first planned.
#[test(compio::test)]
async fn verified_move_keeping_both_removes_the_source() {
    let (_tmp, dst, from, to) = across_devices();

    Context::new(Controller::default())
        .with_verify(true)
        .on_replace(|_, _| Box::pin(async { ReplaceResult::KeepBoth(false) }))
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .ok()
        .unwrap();

    assert!(!from.exists());
    assert_eq!(fs::read_to_string(&to).unwrap(), "old");
    assert_eq!(names(dst.path()).len(), 2);
}

#[test(compio::test)]
async fn cancelling_while_verifying_keeps_the_source_and_discards_the_copy() {
    let (_tmp, _dst, from, to) = across_devices();
    let controller = Controller::default();
    let cancel = controller.clone();

    let result = verifying_context(controller.clone())
        .on_progress(move |_, progress| {
            if progress.verifying.is_some() {
                cancel.cancel();
            }
        })
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    assert!(result.is_err());
    assert!(controller.is_cancelled(), "reported as cancelled");
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_untouched(&to);
}

/// Saving comes before reading back, and its answer is as unknown as without verification.
#[test(compio::test)]
async fn lost_ack_of_saving_a_copy_to_verify_keeps_the_source() {
    let (_tmp, dst, from, to) = across_devices();
    fs::remove_file(&to).unwrap();
    let _lost = LostAck::at(Stage::Save, dst.path());

    let result = verifying_context(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;

    unconfirmed(result);
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
}

/// Copies are compared and counted; a move that only links has nothing to compare.
#[test(compio::test)]
async fn only_copied_files_count_as_verified() {
    let tmp = tempdir().unwrap();
    let from = make_tree(tmp.path());
    let (copy, moved) = (tmp.path().join("copy"), tmp.path().join("moved"));

    let mut ctx = verifying_context(Controller::default());
    ctx.recursive_copy_or_move([(from.clone(), copy.clone())], Method::Copy)
        .await
        .ok()
        .unwrap();
    assert_tree_complete(&copy);
    // The two files; folders and the symlink have no content to compare
    assert_eq!(ctx.op_sel.verified, 2);

    let mut ctx = verifying_context(Controller::default());
    ctx.recursive_copy_or_move([(from.clone(), moved.clone())], MOVE)
        .await
        .ok()
        .unwrap();
    assert!(!from.exists());
    assert_eq!(ctx.op_sel.verified, 0);
    assert!(ctx.op_sel.moved_in_place);
}

/// The copy of the first item was compared, but the second one has its place now.
#[test(compio::test)]
async fn a_verified_copy_that_a_later_item_replaced_counts_as_left_out() {
    let (tmp, dst) = (tempdir().unwrap(), tempdir().unwrap());
    let to = dst.path().join("photo.jpg");
    let pairs = ["June", "May"].map(|folder| {
        let from = tmp.path().join(folder);
        fs::write(&from, folder).unwrap();
        (from, to.clone())
    });

    let mut ctx = verifying_context(Controller::default());
    ctx.recursive_copy_or_move(pairs, Method::Copy)
        .await
        .ok()
        .unwrap();

    assert_eq!(fs::read(&to).unwrap(), b"May");
    assert_eq!((ctx.op_sel.verified, ctx.op_sel.left_out), (1, 1));
}

#[test(compio::test)]
async fn same_device_move_removes_source_tree() {
    let tmp = tempdir().unwrap();
    let from = make_tree(tmp.path());
    let to = tmp.path().join("moved");

    let mut ctx = Context::new(Controller::default());
    ctx.recursive_copy_or_move(
        [(from.clone(), to.clone())],
        Method::Move {
            cross_device_copy: true,
        },
    )
    .await
    .ok()
    .unwrap();

    assert!(from.symlink_metadata().is_err(), "source should be gone");
    assert_tree_complete(&to);
    assert_eq!(names(tmp.path()), ["moved"]);
}

#[test(compio::test)]
async fn the_conflict_count_of_each_question_leaves_out_the_answered_ones() {
    for method in [Method::Copy, MOVE] {
        let tmp = tempdir().unwrap();
        let [from, to] = ["from", "to"].map(|name| tmp.path().join(name));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        for name in ["a", "b", "c"] {
            fs::write(from.join(name), name).unwrap();
            fs::write(to.join(name), "old").unwrap();
        }
        let counts = Rc::new(RefCell::new(Vec::new()));
        let answers = RefCell::new(
            [
                ReplaceResult::Replace(false),
                ReplaceResult::KeepBoth(false),
                ReplaceResult::Skip(false),
            ]
            .into_iter(),
        );
        let mut ctx = Context::new(Controller::default()).on_replace({
            let counts = counts.clone();
            move |_, remaining| {
                counts.borrow_mut().push(remaining);
                let answer = answers.borrow_mut().next().unwrap();
                Box::pin(async move { answer })
            }
        });
        let items = ["a", "b", "c"].map(|name| (from.join(name), to.join(name)));
        ctx.recursive_copy_or_move(items, method)
            .await
            .ok()
            .unwrap();

        assert_eq!(*counts.borrow(), [3, 2, 1]);
    }
}

#[test(compio::test)]
async fn the_question_counts_a_file_whose_name_an_earlier_keep_both_took() {
    let tmp = tempdir().unwrap();
    let [from, to] = ["from", "to"].map(|name| tmp.path().join(name));
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    let numbered = format!("photo ({} 1)", fl!("copy_noun"));
    for name in ["photo", numbered.as_str()] {
        fs::write(from.join(name), "new").unwrap();
    }
    fs::write(to.join("photo"), "old").unwrap();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let answers =
        RefCell::new([ReplaceResult::KeepBoth(false), ReplaceResult::Skip(false)].into_iter());
    let mut ctx = Context::new(Controller::default()).on_replace({
        let asked = asked.clone();
        move |op, remaining| {
            asked.borrow_mut().push((op.to.clone(), remaining));
            let answer = answers.borrow_mut().next().unwrap();
            Box::pin(async move { answer })
        }
    });
    // `photo` sorts before its numbered name, whatever order the drive lists them in
    ctx.reverse_walk = Some(false);
    ctx.recursive_copy_or_move([(from, to.clone())], Method::Copy)
        .await
        .ok()
        .unwrap();

    assert_eq!(
        *asked.borrow(),
        [(to.join("photo"), 1), (to.join(&numbered), 1)]
    );
}

/// Runs the transfer of `from` to `to` and gives the message of its failure and the lines it
/// logged.
async fn failure_of(
    mut ctx: Context,
    from: &Path,
    to: &Path,
    method: Method,
) -> (String, Vec<String>) {
    let result = ctx
        .recursive_copy_or_move([(from.to_path_buf(), to.to_path_buf())], method)
        .await;
    let message = result.err().expect("the transfer must fail").to_string();
    (message, ctx.logged.take())
}

/// The log has exactly one line for the failure of `step`, with both full paths.
fn assert_logged(lines: &[String], step: &str, verb: &str, from: &Path, to: &Path) {
    let prefix = format!(
        "failed to {step} while {verb} {} to {}: ",
        from.display(),
        to.display()
    );
    let found = lines
        .iter()
        .filter(|line| line.starts_with(&prefix))
        .count();
    assert_eq!(found, 1, "{prefix:?} not once in {lines:?}");
}

/// What a refused creation of the item says: the step, the cause and the advice.
fn refused_creation_of(name: &str) -> String {
    let step = fl!("step-create", name = name, cause = "Permission denied");
    format!("{step}\n{}", fl!("copy-not-created", name = name))
}

/// What a refused creation of the item says: the step, the cause and the advice.
fn refused_creation(step: String) -> String {
    format!("{step}\n{}", fl!("copy-not-created", name = "a.txt"))
}

/// Every part of copying or moving that the program knows says in the dialog which one failed,
/// with the cause and without paths, and says the same in the log with both full paths. The
/// source and an existing destination are kept. Local folders, so the same rule holds with and
/// without the file service.
#[test(compio::test)]
async fn each_failed_step_is_told_in_the_dialog_and_the_log() {
    let denied = "Permission denied";
    let locked = |dir: &Path| fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
    let unlocked =
        |dir: &Path| fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();

    // A folder that allows no new entries: creating the item, as a copy and as a move, as a
    // new name and in place of an existing file
    for (method, verb, replace, text) in [
        (
            Method::Copy,
            "copying",
            false,
            refused_creation(fl!("step-create", name = "a.txt", cause = denied)),
        ),
        (
            Method::Copy,
            "copying",
            true,
            refused_creation(fl!("step-create", name = "a.txt", cause = denied)),
        ),
        (
            MOVE,
            "moving",
            false,
            refused_creation(fl!("step-place", name = "a.txt", cause = denied)),
        ),
        (
            MOVE,
            "moving",
            true,
            refused_creation(fl!("step-place", name = "a.txt", cause = denied)),
        ),
    ] {
        let (_tmp, from, to) = fixture();
        let folder = to.parent().unwrap().to_path_buf();
        if !replace {
            fs::remove_file(&to).unwrap();
        }
        locked(&folder);
        let (message, logged) =
            failure_of(replacing_context(Controller::default()), &from, &to, method).await;
        unlocked(&folder);
        assert_eq!(message, text, "{verb} {replace}");
        assert_logged(&logged, "create the destination entry", verb, &from, &to);
        assert_eq!(fs::read(&from).unwrap().len(), BIG);
        assert_eq!(names(&folder), if replace { vec!["a.txt"] } else { vec![] });
    }

    // A link and a folder
    for (kind, text) in [
        ("link", fl!("step-link", name = "a.txt", cause = denied)),
        ("folder", fl!("step-folder", name = "a.txt", cause = denied)),
    ] {
        let (_tmp, from, to) = fixture();
        let (from, to) = (from.with_file_name("item"), to.with_file_name("item"));
        let folder = to.parent().unwrap().to_path_buf();
        fs::remove_file(folder.join("a.txt")).unwrap();
        if kind == "link" {
            symlink("a.txt", &from).unwrap();
        } else {
            fs::create_dir(&from).unwrap();
        }
        locked(&folder);
        let (message, logged) = failure_of(
            Context::new(Controller::default()),
            &from,
            &to,
            Method::Copy,
        )
        .await;
        unlocked(&folder);
        let expected = refused_creation(text).replace("a.txt", "item");
        assert_eq!(message, expected, "{kind}");
        assert_logged(
            &logged,
            "create the destination entry",
            "copying",
            &from,
            &to,
        );
        assert!(fs::symlink_metadata(&from).is_ok());
        assert!(names(&folder).is_empty());
    }

    // Where the drive has no hard links, a move renames the original into the folder
    {
        let (_tmp, from, to) = fixture();
        let folder = to.parent().unwrap().to_path_buf();
        fs::remove_file(&to).unwrap();
        let mut ctx = Context::new(Controller::default());
        ctx.before_hard_link = Some(Box::new(|_| Err(io::Error::from_raw_os_error(libc::EPERM))));
        locked(&folder);
        let (message, logged) = failure_of(ctx, &from, &to, MOVE).await;
        unlocked(&folder);
        assert_eq!(message, fl!("step-rename", name = "a.txt", cause = denied));
        assert_logged(
            &logged,
            "rename the original into the destination",
            "moving",
            &from,
            &to,
        );
        assert!(from.exists());
    }

    // The copy of a move is in place, and its original cannot be removed
    {
        let (_tmp, from, to) = fixture();
        fs::remove_file(&to).unwrap();
        let source_folder = from.parent().unwrap().to_path_buf();
        locked(&source_folder);
        let (message, logged) =
            failure_of(Context::new(Controller::default()), &from, &to, MOVE).await;
        unlocked(&source_folder);
        assert_eq!(message, fl!("step-remove", name = "a.txt", cause = denied));
        assert_logged(&logged, "remove the original", "moving", &from, &to);
        assert!(from.exists());
        assert_eq!(fs::read(&to).unwrap().len(), BIG);
    }

    // Saving and checking the copy of a verified move across drives
    {
        let (_tmp, _dst, from, to) = across_devices();
        let mut ctx = replacing_context(Controller::default()).with_verify(true);
        ctx.fail_sync = true;
        let (message, logged) = failure_of(ctx, &from, &to, MOVE).await;
        let cause = io::Error::from_raw_os_error(libc::ENOSPC).to_string();
        let cause = cause.split(" (os error").next().unwrap();
        assert_eq!(message, fl!("step-save", name = "a.txt", cause = cause));
        assert_logged(&logged, "save the copy", "moving", &from, &to);
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");

        let (_tmp, dst, from, to) = across_devices();
        let _tamper = Tamper::in_dir(dst.path(), |copy| {
            fs::set_permissions(copy, fs::Permissions::from_mode(0o000)).unwrap();
        });
        let ctx = replacing_context(Controller::default()).with_verify(true);
        let (message, logged) = failure_of(ctx, &from, &to, MOVE).await;
        assert_eq!(message, fl!("step-check", name = "a.txt", cause = denied));
        assert_logged(&logged, "check the copy", "moving", &from, &to);
        assert!(from.exists());
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");
    }
}

/// A replacement that fails keeps the destination and the source of a move, and removes its
/// temporary file, so the message tells nothing about leftovers.
#[test(compio::test)]
async fn a_failed_replacement_keeps_both_files_and_reports_no_leftover() {
    for method in [Method::Copy, MOVE] {
        let (_tmp, dst, from, to) = across_devices();
        let mut ctx = replacing_context(Controller::default());
        ctx.fail_copy_after = Some(256 * 1024);

        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await;

        let error = result.err().expect("the copy must fail");
        assert!(
            matches!(error.kind, OperationErrorType::Generic(_)),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");
        assert_eq!(names(dst.path()), ["a.txt"]);
        assert_eq!(fs::read(&from).unwrap().len(), BIG);
    }
}

/// A failed replacement that cannot remove its temporary file says where it is, and what to do
/// about it, whether writing it or giving it the name failed.
#[test(compio::test)]
async fn a_failed_replacement_names_the_temporary_file_it_could_not_remove() {
    for (moving, during_write) in [(false, false), (true, false), (false, true), (true, true)] {
        let method = if moving { MOVE } else { Method::Copy };
        let (_tmp, dst, from, to) = across_devices();
        let folder = dst.path().to_path_buf();
        let locked = folder.clone();
        // The folder becomes read-only while the file is written, so that giving the copy its
        // name fails, and so does removing it
        let mut ctx = replacing_context(Controller::default()).on_progress(move |_, progress| {
            if progress.current_bytes > 0 {
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
            }
        });
        if during_write {
            ctx.fail_copy_after = Some(256 * 1024);
        }

        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await;

        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let error = result.err().expect("the replacement must fail");
        let OperationErrorType::LeftBehind { cause, note } = &error.kind else {
            panic!("no leftover reported: {error}");
        };
        let temporary = names(&folder)
            .into_iter()
            .find(|name| name != "a.txt")
            .expect("the temporary file stays");
        let path = folder.join(temporary).display().to_string();
        assert_eq!(note, &fl!("temporary-copy-left-behind", path = path));
        assert!(note.contains("before trying again"), "{note}");
        let expected = if during_write {
            fl!("step-write", name = "a.txt", cause = "injected failure")
        } else {
            fl!("step-replace", name = "a.txt", cause = "Permission denied")
        };
        assert_eq!(cause, &expected);
        let verb = if moving { "moving" } else { "copying" };
        let step = if during_write {
            "write the copy"
        } else {
            "replace the existing file"
        };
        assert_logged(&ctx.logged.borrow(), step, verb, &from, &to);
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");
        assert_eq!(fs::read(&from).unwrap().len(), BIG);
    }
}

/// The dialog tells whether the original could not be read or the copy could not be written.
#[test(compio::test)]
async fn a_failed_copy_tells_whether_reading_or_writing_failed() {
    for moving in [false, true] {
        let method = || if moving { MOVE } else { Method::Copy };
        let (_tmp, dst, from, to) = across_devices();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o000)).unwrap();
        let mut ctx = replacing_context(Controller::default());
        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method())
            .await;
        fs::set_permissions(&from, fs::Permissions::from_mode(0o644)).unwrap();
        let message = result
            .err()
            .expect("the original is unreadable")
            .to_string();
        let expected = fl!("step-read", name = "a.txt", cause = "Permission denied");
        assert_eq!(message, expected);

        let mut ctx = replacing_context(Controller::default());
        ctx.fail_copy_after = Some(256 * 1024);
        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], method())
            .await;
        let message = result.err().expect("the write is refused").to_string();
        let expected = fl!("step-write", name = "a.txt", cause = "injected failure");
        assert_eq!(message, expected);
        assert_eq!(fs::read_to_string(&to).unwrap(), "old");
        assert_eq!(names(dst.path()), ["a.txt"]);
    }
}

/// A folder that cannot be listed, and a file that cannot be copied at all, are told by their
/// names before anything is changed; the log says which folder was being copied where.
#[test(compio::test)]
async fn a_failed_listing_names_the_item_and_is_logged() {
    let tmp = tempdir().unwrap();
    let (folder, to) = (tmp.path().join("album"), tmp.path().join("dst"));
    fs::create_dir_all(folder.join("locked")).unwrap();
    fs::create_dir(&to).unwrap();
    fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let mut ctx = Context::new(Controller::default());

    let result = ctx
        .recursive_copy_or_move([(folder.clone(), to.join("album"))], Method::Copy)
        .await;

    fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    let message = result.err().expect("the folder is unreadable").to_string();
    let expected = fl!(
        "step-read",
        name = "album/locked",
        cause = "Permission denied"
    );
    assert_eq!(message, expected);
    let logged = ctx.logged.borrow().join("\n");
    for expected in [
        "list",
        &folder.join("locked").display().to_string(),
        &folder.display().to_string(),
        &to.join("album").display().to_string(),
    ] {
        assert!(logged.contains(expected), "{expected:?} not in {logged}");
    }
    assert!(!to.join("album").exists());

    fs::remove_dir(folder.join("locked")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(folder.join("socket")).unwrap();
    let mut ctx = Context::new(Controller::default());
    let result = ctx
        .recursive_copy_or_move([(folder.clone(), to.join("album"))], Method::Copy)
        .await;
    let message = result.err().expect("a socket cannot be copied").to_string();
    assert_eq!(message, fl!("step-special", name = "album/socket"));
    assert!(!to.join("album").exists());
}

/// When the drive reports the failed saving of several files, the dialog names each of them, and
/// the log has a line for each.
#[test(compio::test)]
async fn a_batch_save_failure_names_every_file_that_was_not_saved() {
    let ctx = Context::new(Controller::default());
    // A device cannot be synced, whatever the path is said to be
    let mut files = Vec::new();
    for (device, name) in [("/dev/null", "second"), ("/dev/zero", "first")] {
        let file = compio::fs::File::open(device).await.unwrap();
        files.push((file, PathBuf::from("/destination").join(name)));
    }

    let error = ctx.flush(files).await.expect_err("nothing can be saved");

    let cause = io::Error::from_raw_os_error(libc::EINVAL).to_string();
    let cause = cause.split(" (os error").next().unwrap();
    let expected = [
        fl!("step-save", name = "first", cause = cause),
        fl!("step-save", name = "second", cause = cause),
    ];
    assert_eq!(error.to_string(), expected.join("\n"));
    let logged = ctx.logged.borrow().join("\n");
    for path in ["/destination/first", "/destination/second"] {
        assert!(logged.contains(path), "{path} not in {logged}");
    }
}

/// Of two files of one name in different subfolders, the dialog tells which failed by its place
/// in the copied folder, and the folder itself by its own name.
#[test(compio::test)]
async fn a_failed_file_is_told_by_its_place_in_the_copied_folder() {
    let tmp = tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    for folder in ["a", "b"] {
        fs::create_dir_all(src.join("album").join(folder)).unwrap();
        fs::write(src.join("album").join(folder).join("report.pdf"), "x").unwrap();
    }
    let locked = dst.join("album/b");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

    let (message, logged) = failure_of(
        Context::new(Controller::default()),
        &src.join("album"),
        &dst.join("album"),
        Method::Copy,
    )
    .await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    let name = "album/b/report.pdf";
    let step = fl!("step-create", name = name, cause = "Permission denied");
    let advice = fl!("copy-not-created", name = name);
    assert_eq!(message, format!("{step}\n{advice}"));
    assert!(
        logged
            .iter()
            .any(|line| line.contains("album/b/report.pdf"))
    );
    assert!(src.join("album/b/report.pdf").exists());
}

/// Saving two files of one name in different subfolders to storage fails for each, and the
/// dialog tells them apart by their place in the copied folder.
#[test(compio::test)]
async fn a_batch_save_failure_tells_same_named_files_by_their_place() {
    let mut ctx = Context::new(Controller::default());
    ctx.destinations = vec![PathBuf::from("/destination/photos")];
    let mut files = Vec::new();
    for (device, folder) in [("/dev/zero", "2024/May"), ("/dev/null", "2023/May")] {
        let file = compio::fs::File::open(device).await.unwrap();
        let path = PathBuf::from("/destination/photos")
            .join(folder)
            .join("report.pdf");
        files.push((file, path));
    }

    let error = ctx.flush(files).await.expect_err("nothing can be saved");

    let cause = io::Error::from_raw_os_error(libc::EINVAL).to_string();
    let cause = cause.split(" (os error").next().unwrap();
    let expected = [
        fl!(
            "step-save",
            name = "photos/2023/May/report.pdf",
            cause = cause
        ),
        fl!(
            "step-save",
            name = "photos/2024/May/report.pdf",
            cause = cause
        ),
    ];
    assert_eq!(error.to_string(), expected.join("\n"));
}

/// A copy merging a folder into the folder that holds the outer folder of the same name tells the
/// destination files apart by their place from the destination, not from the source.
#[test(compio::test)]
async fn a_save_failure_in_a_merge_of_nested_same_named_folders_keeps_every_folder() {
    let mut ctx = Context::new(Controller::default());
    ctx.destinations = vec![PathBuf::from("/work/album")];
    let mut files = Vec::new();
    for (device, folder) in [("/dev/zero", "album"), ("/dev/null", "")] {
        let file = compio::fs::File::open(device).await.unwrap();
        files.push((
            file,
            PathBuf::from("/work/album").join(folder).join("report.pdf"),
        ));
    }

    let error = ctx.flush(files).await.expect_err("nothing can be saved");

    let cause = io::Error::from_raw_os_error(libc::EINVAL).to_string();
    let cause = cause.split(" (os error").next().unwrap();
    let expected = [
        fl!("step-save", name = "album/album/report.pdf", cause = cause),
        fl!("step-save", name = "album/report.pdf", cause = cause),
    ];
    assert_eq!(error.to_string(), expected.join("\n"));
}

/// A folder and a file inside it can be selected together. Each failure is told by the place in
/// the selected item that was walked: the folder's file by its subfolder, the file alone by its
/// name. Either order of the drive's listing gives the same text.
#[test(compio::test)]
async fn a_failed_file_is_told_by_the_item_it_was_copied_with() {
    for reverse in [false, true] {
        let tmp = tempdir().unwrap();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        for folder in ["a", "b"] {
            fs::create_dir_all(src.join("reports").join(folder)).unwrap();
            fs::write(src.join("reports").join(folder).join("report.pdf"), "x").unwrap();
        }
        let locked = dst.join("reports/b");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let items = [
            (src.join("reports"), dst.join("reports")),
            (src.join("reports/b/report.pdf"), dst.join("report.pdf")),
        ];

        let mut ctx = Context::new(Controller::default());
        ctx.reverse_walk = Some(reverse);
        let folder_failure = ctx
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await
            .err()
            .expect("the subfolder allows no new files");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        fs::set_permissions(&dst, fs::Permissions::from_mode(0o555)).unwrap();
        let mut ctx = Context::new(Controller::default());
        let file_failure = ctx
            .recursive_copy_or_move(items[1..].to_vec(), Method::Copy)
            .await
            .err()
            .expect("the folder allows no new files");
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            folder_failure.to_string(),
            refused_creation_of("reports/b/report.pdf"),
            "{reverse}"
        );
        assert_eq!(
            file_failure.to_string(),
            refused_creation_of("report.pdf"),
            "{reverse}"
        );
    }
}

/// A folder of the destination that holds the name of a file being copied is told by its place
/// in the copied folder.
#[test(compio::test)]
async fn a_folder_in_the_name_of_a_copied_file_is_told_by_its_place() {
    let tmp = tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    for folder in ["a", "b"] {
        fs::create_dir_all(src.join("album").join(folder)).unwrap();
        fs::write(src.join("album").join(folder).join("report.pdf"), "x").unwrap();
    }
    fs::create_dir_all(dst.join("album/b/report.pdf")).unwrap();

    let (message, _) = failure_of(
        Context::new(Controller::default()),
        &src.join("album"),
        &dst.join("album"),
        Method::Copy,
    )
    .await;

    assert_eq!(
        message,
        fl!("destination-name-taken", name = "album/b/report.pdf")
    );
}

/// In place of the file it leads to, a link would lead to itself and the file would be gone.
#[test(compio::test)]
async fn a_link_never_replaces_the_file_it_leads_to() {
    use ReplaceResult::{KeepBoth, Replace, Skip};

    for (moving, in_folder) in [(false, false), (false, true), (true, false), (true, true)] {
        // With "Apply to all" given for the file before it
        for answer in [Replace(true), Skip(false), KeepBoth(false)] {
            let tmp = tempdir().unwrap();
            let (desktop, documents) = (tmp.path().join("desktop"), tmp.path().join("documents"));
            for folder in [&desktop, &documents] {
                fs::create_dir(folder).unwrap();
            }
            fs::write(desktop.join("a"), "new").unwrap();
            fs::write(documents.join("a"), "old").unwrap();
            let (link, report) = (desktop.join("report.pdf"), documents.join("report.pdf"));
            fs::write(&report, "precious").unwrap();
            symlink("../documents/report.pdf", &link).unwrap();
            let mut ctx = Context::new(Controller::default())
                .on_replace(move |_, _| Box::pin(async move { answer }));
            ctx.reverse_walk = Some(false);
            let items = if in_folder {
                vec![(desktop.clone(), documents.clone())]
            } else {
                vec![
                    (desktop.join("a"), documents.join("a")),
                    (link.clone(), report.clone()),
                ]
            };

            let result = ctx
                .recursive_copy_or_move(items, if moving { MOVE } else { Method::Copy })
                .await;

            let case = format!("moving {moving}, in folder {in_folder}, {answer:?}");
            assert!(fs::symlink_metadata(&report).unwrap().is_file(), "{case}");
            assert_eq!(fs::read(&report).unwrap(), b"precious", "{case}");
            let kept_both = answer == KeepBoth(false);
            assert_eq!(
                fs::read_link(&link).is_ok(),
                !(moving && kept_both),
                "{case}"
            );
            if let Replace(_) = answer {
                let place = if in_folder {
                    "desktop/report.pdf"
                } else {
                    "report.pdf"
                };
                let expected = fl!("step-same-file", name = place);
                assert_eq!(result.err().unwrap().to_string(), expected, "{case}");
            }
        }
    }
}

/// An older hard-linked copy of a folder holds a file that the folder has under another name now.
#[test(compio::test)]
async fn replacing_a_hard_link_to_another_source_leaves_nothing_out() {
    for moving in [false, true] {
        for reverse in [false, true] {
            // What the backup holds: links to `log.1` or `same`
            for backup in [
                &["log"][..],
                &["log", "log.1"],
                &["twin"],
                &["same", "twin"],
            ] {
                let tmp = tempdir().unwrap();
                let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
                fs::create_dir(&from).unwrap();
                fs::create_dir(&to).unwrap();
                fs::write(from.join("log"), "today").unwrap();
                fs::write(from.join("log.1"), "yesterday").unwrap();
                fs::write(from.join("same"), "same").unwrap();
                fs::hard_link(from.join("same"), from.join("twin")).unwrap();
                for name in backup {
                    let linked = if name.starts_with("log") {
                        "log.1"
                    } else {
                        "same"
                    };
                    fs::hard_link(from.join(linked), to.join(name)).unwrap();
                }
                let mut ctx = Context::new(Controller::default())
                    .on_replace(|_, _| Box::pin(async { ReplaceResult::Replace(true) }));
                ctx.reverse_walk = Some(reverse);

                ctx.recursive_copy_or_move(
                    [(from.clone(), to.clone())],
                    if moving { MOVE } else { Method::Copy },
                )
                .await
                .unwrap();

                let case = format!("moving {moving}, reverse {reverse}, {backup:?}");
                assert_eq!(from.exists(), !moving, "{case}");
                for (name, content) in [
                    ("log", "today"),
                    ("log.1", "yesterday"),
                    ("same", "same"),
                    ("twin", "same"),
                ] {
                    let found = fs::read_to_string(to.join(name)).ok();
                    assert_eq!(found.as_deref(), Some(content), "{name}: {case}");
                }
                assert_eq!(names(&to), ["log", "log.1", "same", "twin"], "{case}");
            }
        }
    }
}

/// As above, with names that only a drive that ignores case takes for one.
#[test(compio::test)]
async fn hard_links_whose_names_differ_only_in_case_are_moved_without_a_question() {
    for reverse in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        fs::write(from.join("report.txt"), "renamed").unwrap();
        fs::hard_link(from.join("report.txt"), to.join("Report.txt")).unwrap();
        fs::write(from.join("Report.txt"), "new").unwrap();
        let mut ctx = Context::new(Controller::default())
            .on_replace(|op, _| panic!("asked about {:?}", op.from));
        ctx.replace_result_opt = Some(ReplaceResult::Replace(true));
        ctx.reverse_walk = Some(reverse);

        ctx.recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await
            .unwrap();

        assert!(!from.exists(), "{reverse}");
        assert_eq!(names(&to), ["Report.txt", "report.txt"], "{reverse}");
        for (name, content) in [("report.txt", "renamed"), ("Report.txt", "new")] {
            let found = fs::read_to_string(to.join(name)).unwrap();
            assert_eq!(found, content, "{reverse}");
        }
    }
}

/// Two items meet through a linked folder at the destination, and the second is not recognised.
#[test(compio::test)]
async fn an_original_stays_when_an_unnoticed_item_replaced_its_link() {
    for reverse in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        for folder in ["from/one", "from/two", "to/one"] {
            fs::create_dir_all(tmp.path().join(folder)).unwrap();
        }
        symlink("one", to.join("two")).unwrap();
        fs::write(from.join("one/file"), "one").unwrap();
        fs::write(from.join("two/file"), "two").unwrap();
        fs::write(to.join("one/file"), "old").unwrap();
        let mut ctx = Context::new(Controller::default())
            .on_replace(|op, _| panic!("asked about {:?}", op.from));
        ctx.replace_result_opt = Some(ReplaceResult::Replace(true));
        ctx.reverse_walk = Some(reverse);
        ctx.renumbered = true;

        let error = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await
            .err()
            .expect("a move that kept an original must say so");

        let (first, second) = if reverse {
            ("two", "one")
        } else {
            ("one", "two")
        };
        let kept = fs::read_to_string(from.join(first).join("file")).unwrap();
        assert_eq!(kept, first);
        assert_eq!(fs::read_to_string(to.join("one/file")).unwrap(), second);
        let reason = fl!("source-kept-destination-changed");
        assert!(error.to_string().contains(&reason), "{error}");
    }
}

/// As on sshfs, which numbers each path on its own.
#[test(compio::test)]
async fn a_move_succeeds_where_a_new_link_shows_another_identity() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("in/file"), tmp.path().join("out/file"));
    for path in [&from, &to] {
        fs::create_dir(path.parent().unwrap()).unwrap();
    }
    fs::write(&from, "content").unwrap();
    let mut ctx = replacing_context(Controller::default());
    let linked = to.clone();
    ctx.after_link = Some(Box::new(move || {
        let other = linked.with_file_name("other");
        fs::copy(&linked, &other).unwrap();
        fs::rename(other, &linked).unwrap();
    }));

    ctx.recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await
        .unwrap();

    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), b"content");
}

/// FAT numbers a file anew once it left the cache, and the names were on the drive before.
#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored case_insensitive"]
#[test(compio::test)]
async fn a_case_insensitive_drive_that_renumbers_files_still_gets_the_question() {
    for moving in [false, true] {
        for renumbered in [false, true] {
            let tmp = tempdir().unwrap();
            let (from, mount) = (tmp.path().join("from"), tmp.path().join("mount"));
            fs::create_dir(&mount).unwrap();
            let to = case_insensitive_drive(&mount).join("to");
            for (root, name, content) in [
                (&from, "0", "new"),
                (&from, "A.txt", "first"),
                (&from, "Sub/x", "third"),
                (&from, "a.txt", "second"),
                (&from, "sub/x", "fourth"),
                (&to, "0", "old"),
                (&to, "a.txt", "old"),
                (&to, "Sub/x", "old"),
            ] {
                fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
                fs::write(root.join(name), content).unwrap();
            }
            let asked = Rc::new(RefCell::new(Vec::new()));
            let seen = asked.clone();
            let root = from.clone();
            let mut ctx = Context::new(Controller::default()).on_replace(move |op, _| {
                let name = op.from.strip_prefix(&root).unwrap().to_path_buf();
                seen.borrow_mut().push(name);
                Box::pin(async { ReplaceResult::Replace(true) })
            });
            ctx.reverse_walk = Some(false);
            ctx.renumbered = renumbered;
            let result = ctx
                .recursive_copy_or_move(
                    [(from.clone(), to.clone())],
                    if moving { MOVE } else { Method::Copy },
                )
                .await;
            let arrived = ["0", "a.txt", "Sub/x"].map(|name| fs::read_to_string(to.join(name)));
            let status = std::process::Command::new("umount").arg(&mount).status();
            assert!(status.unwrap().success());

            result.unwrap();
            let case = format!("moving {moving}, renumbered {renumbered}");
            assert_eq!(
                *asked.borrow(),
                ["0", "a.txt", "sub/x"].map(PathBuf::from),
                "{case}"
            );
            assert_eq!(
                arrived.map(Result::unwrap),
                ["new", "second", "fourth"],
                "{case}"
            );
            for (name, content) in [("A.txt", "first"), ("Sub/x", "third")] {
                assert_eq!(
                    fs::read_to_string(from.join(name)).unwrap(),
                    content,
                    "{case}"
                );
            }
            assert_eq!(from.join("a.txt").exists(), !moving, "{case}");
        }
    }
}

/// macOS stores the accent of `é` as a character of its own. A folder that ignores case takes both
/// forms for one name. On one drive the files are hard-linked.
#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored case_insensitive"]
#[test(compio::test)]
async fn two_forms_of_an_accent_meet_in_a_case_insensitive_folder_of_the_same_drive() {
    for reverse in [false, true] {
        let tmp = tempdir().unwrap();
        let drive = case_insensitive_drive(tmp.path());
        let (from, to) = (drive.join("from"), drive.join("to"));
        fs::create_dir(&from).unwrap();
        fs::create_dir(&to).unwrap();
        let keep_spellings = std::process::Command::new("chattr")
            .arg("-F")
            .arg(&from)
            .status();
        assert!(keep_spellings.unwrap().success());
        let forms = ["e\u{301}.txt", "\u{e9}.txt"];
        for form in forms {
            fs::write(from.join(form), form).unwrap();
        }
        fs::write(to.join(forms[0]), "old").unwrap();
        let asked = Rc::new(RefCell::new(Vec::new()));
        let seen = asked.clone();
        let mut ctx = Context::new(Controller::default()).on_replace(move |op, _| {
            seen.borrow_mut().push(file_name(&op.from).into_owned());
            Box::pin(async { ReplaceResult::Replace(true) })
        });
        ctx.replace_result_opt = Some(ReplaceResult::Replace(true));
        ctx.reverse_walk = Some(reverse);

        let result = ctx
            .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
            .await;
        let (left, arrived) = (names(&from), names(&to));
        let contents: Vec<_> = [from.join(&left[0]), to.join(&arrived[0])]
            .map(|path| fs::read_to_string(path).unwrap())
            .into();
        let status = std::process::Command::new("umount").arg(&drive).status();
        assert!(status.unwrap().success());

        result.unwrap();
        assert_eq!((left.len(), arrived.len()), (1, 1));
        let second = asked.borrow().clone();
        assert_eq!(second.len(), 1, "{second:?}");
        let first = forms.into_iter().find(|form| *form != second[0]).unwrap();
        assert_eq!(left, [first]);
        assert_eq!(contents, [first, &second[0]]);
    }
}
