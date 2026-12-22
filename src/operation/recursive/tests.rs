use super::*;
use crate::operation::OperationErrorType;
use crate::operation::destination::fault::{Disconnect, LostAck};
use crate::operation::test_support::dir_on_another_device;
use crate::operation::verify::tamper::{Tamper, flip_a_byte};
use std::cell::RefCell;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::time::SystemTime;
use tempfile::{tempdir, tempdir_in};
use test_log::test;

const BIG: usize = 1024 * 1024;

fn replacing_context(controller: Controller) -> Context {
    Context::new(controller).on_replace(|_, _| Box::pin(async { ReplaceResult::Replace(false) }))
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// What a process leaves that stops while writing the second of two small files.
fn cut_off_tree(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let [from, to, store] = ["from", "to", "store"].map(|name| root.join(name));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(from.join("cut"), "whole content").unwrap();
    fs::write(from.join("same"), "copied, not recorded").unwrap();
    fs::write(to.join("cut"), "whole").unwrap();
    fs::write(to.join("same"), "copied, not recorded").unwrap();
    let mut record = TreeRecord::create(&store, &[(from.clone(), to.clone())], false).unwrap();
    for name in ["cut", "same"] {
        record.writing(&from.join(name), &to.join(name), &to.join(name));
    }
    (from, to, store)
}

fn tree_record(store: &Path) -> TreeRecord {
    let found = tree_checkpoint::all(store);
    assert_eq!(found.len(), 1);
    TreeRecord::open(&found[0].path).unwrap()
}

#[test(compio::test)]
async fn resuming_rewrites_a_cut_off_file_without_asking_and_stays_if_it_fails() {
    let tmp = tempdir().unwrap();
    let (from, to, store) = cut_off_tree(tmp.path());
    let items = vec![(from.clone(), to.clone())];
    let same = fs::metadata(to.join("same")).unwrap().ino();

    // The first try fails part way; nothing may be asked, as asking cancels here
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store));
    context.fail_copy_after = Some(1);
    assert!(
        context
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await
            .is_err()
    );
    assert!(!to.join("cut").exists());

    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store));
    let flow = context
        .recursive_copy_or_move(items, Method::Copy)
        .await
        .unwrap();

    assert!(flow == OpFlow::Continue);
    assert_eq!(fs::read_to_string(to.join("cut")).unwrap(), "whole content");
    assert_eq!(fs::metadata(to.join("same")).unwrap().ino(), same);
    assert_eq!(names(&store), [] as [&str; 0]);
}

#[test(compio::test)]
async fn resuming_asks_before_replacing_a_file_that_it_only_found_to_match() {
    let tmp = tempdir().unwrap();
    let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    // Copied in this order, so that the last one can fail after the others were looked at
    let names_in_order = ["found", "taken", "edited", "written", "last", "later"];
    let items = names_in_order.map(|name| (from.join(name), to.join(name)));
    let large = "n".repeat(BIG);
    for name in names_in_order {
        let content = if name == "taken" { &large } else { name };
        fs::write(from.join(name), content).unwrap();
    }
    let mut record = TreeRecord::create(&store, &items, false).unwrap();
    let writing = |record: &mut TreeRecord, name: &str| {
        record.writing(&from.join(name), &to.join(name), &to.join(name));
    };
    // There before the job, which never wrote it
    fs::write(to.join("found"), "found").unwrap();
    // A large file whose held name another file took
    writing(&mut record, "taken");
    drop(Checkpoint::create(&store, &from.join("taken"), &to.join("taken"), false).unwrap());
    fs::remove_file(to.join("taken")).unwrap();
    fs::write(to.join("taken"), &large).unwrap();
    // Copied by the job, then edited, and the source given the same edit
    writing(&mut record, "edited");
    fs::write(to.join("edited"), "as copied").unwrap();
    record.copied(&from.join("edited"), &to.join("edited"), &to.join("edited"));
    fs::write(to.join("edited"), "edited").unwrap();
    // There before the job, and asked about only after the edited one
    fs::write(to.join("later"), "old").unwrap();
    // Written by the job, which stopped before recording it as copied
    writing(&mut record, "written");
    fs::write(to.join("written"), "written").unwrap();
    drop(record);

    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store));
    context.fail_copy_after = Some(1);
    assert!(
        context
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await
            .is_err()
    );
    for name in ["found", "taken", "edited", "written"] {
        fs::write(from.join(name), "changed since").unwrap();
    }

    let asked = Rc::new(RefCell::new(Vec::new()));
    let counts = Rc::new(RefCell::new(Vec::new()));
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store))
        .on_replace({
            let (asked, counts) = (asked.clone(), counts.clone());
            move |op, remaining| {
                asked.borrow_mut().push(op.to.clone());
                counts.borrow_mut().push(remaining);
                Box::pin(async { ReplaceResult::Skip(false) })
            }
        });
    context
        .recursive_copy_or_move(items, Method::Copy)
        .await
        .unwrap();

    assert_eq!(
        asked.take(),
        ["found", "taken", "edited", "later"].map(|name| to.join(name))
    );
    // Each question counts its own file, also one the first count left out
    assert_eq!(*counts.borrow(), [2, 2, 2, 1]);
    for (name, content) in [
        ("found", "found"),
        ("taken", large.as_str()),
        ("edited", "edited"),
        ("later", "old"),
        // The job's own copy is replaced as before
        ("written", "changed since"),
        ("last", "last"),
    ] {
        assert_eq!(
            fs::read_to_string(to.join(name)).unwrap(),
            content,
            "{name}"
        );
    }
    assert_eq!(names(&store), [] as [&str; 0]);
}

#[test(compio::test)]
async fn resuming_keeps_both_without_taking_a_later_same_named_items_name() {
    let tmp = tempdir().unwrap();
    let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
    for dir in [from.join("a"), from.join("b"), to.clone()] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(from.join("big.bin"), "b".repeat(BIG)).unwrap();
    fs::write(from.join("a/report.txt"), "first").unwrap();
    fs::write(from.join("b/report.txt"), "second").unwrap();
    fs::write(from.join("x.txt"), "new x").unwrap();
    fs::write(to.join("report.txt"), "old").unwrap();
    fs::write(to.join("x.txt"), "old x").unwrap();
    // As planned for the job: the second report.txt has a numbered name of its own
    let numbered = |n| to.join(format!("report ({} {n}).txt", fl!("copy_noun")));
    let items = vec![
        (from.join("big.bin"), to.join("big.bin")),
        (from.join("a/report.txt"), to.join("report.txt")),
        (from.join("x.txt"), to.join("x.txt")),
        (from.join("b/report.txt"), numbered(1)),
    ];
    drop(TreeRecord::create(&store, &items, false).unwrap());

    // Interrupted while writing big.bin, before any question
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store));
    context.fail_copy_after = Some(1);
    assert!(
        context
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await
            .is_err()
    );

    // Resumed: Keep both for the first report.txt, then Replace for all for x.txt
    let asked = Rc::new(Cell::new(0));
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store))
        .on_replace({
            let asked = asked.clone();
            move |_, _| {
                let n = asked.replace(asked.get() + 1);
                let answer = [ReplaceResult::KeepBoth(false), ReplaceResult::Replace(true)][n];
                Box::pin(async move { answer })
            }
        });
    context
        .recursive_copy_or_move(items, Method::Copy)
        .await
        .unwrap();

    assert_eq!(asked.get(), 2);
    for (path, content) in [
        (to.join("report.txt"), "old"),
        (numbered(2), "first"),
        (numbered(1), "second"),
        (to.join("x.txt"), "new x"),
    ] {
        assert_eq!(fs::read_to_string(&path).unwrap(), content, "{path:?}");
    }
    assert_eq!(fs::read(to.join("big.bin")).unwrap().len(), BIG);
    assert_eq!(names(&store), [] as [&str; 0]);
}

#[test(compio::test)]
async fn a_copy_of_several_files_records_each_while_it_runs_and_keeps_no_record() {
    for cancel in [false, true] {
        let tmp = tempdir().unwrap();
        let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
        fs::create_dir(&from).unwrap();
        for name in ["a", "b", "c"] {
            fs::write(from.join(name), name).unwrap();
        }
        let seen = Rc::new(RefCell::new(Vec::new()));
        let controller = Controller::default();
        let mut context = Context::new(controller.clone())
            .with_recovery(Some(store.clone()))
            .on_progress({
                let (seen, store) = (seen.clone(), store.clone());
                move |_, progress| {
                    for found in tree_checkpoint::all(&store) {
                        seen.borrow_mut().push(found.journal.copied());
                    }
                    if cancel && progress.files_done == 2 {
                        controller.cancel();
                    }
                }
            });

        let result = context
            .recursive_copy_or_move([(from, to)], Method::Copy)
            .await;

        assert_eq!(result.is_err(), cancel);
        let mut seen = seen.take();
        seen.dedup();
        assert_eq!(
            seen,
            if cancel {
                vec![0, 1, 2]
            } else {
                vec![0, 1, 2, 3]
            }
        );
        assert_eq!(names(&store), [] as [&str; 0]);
    }
}

#[test(compio::test)]
async fn a_copy_with_a_checkpoint_ends_like_any_other_and_keeps_none() {
    for verify in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to, store) = (
            tmp.path().join("big"),
            tmp.path().join("dst"),
            tmp.path().join("store"),
        );
        fs::write(&from, vec![b'n'; BIG]).unwrap();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o400)).unwrap();
        fs::create_dir(&to).unwrap();
        let to = to.join("big");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut context = Context::new(Controller::default())
            .with_verify(verify)
            .with_recovery(Some(store.clone()))
            .on_progress({
                let (seen, to, store) = (seen.clone(), to.clone(), store.clone());
                move |_, progress| {
                    let records = copy_checkpoint::saved(&store).len();
                    let held = fs::metadata(&to).map(|there| there.len()).ok();
                    seen.borrow_mut()
                        .push((progress.current_bytes, held, records));
                }
            });

        context
            .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
            .await
            .unwrap();

        // Recorded while it ran, with its name taken but nothing in it before the end
        assert!(
            seen.borrow()
                .iter()
                .any(|&(bytes, held, records)| bytes > 0 && held == Some(0) && records == 1)
        );
        assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
        assert_eq!(names(to.parent().unwrap()), ["big"]);
        assert_eq!(names(&store), [] as [&str; 0]);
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
async fn a_failed_or_cancelled_copy_removes_its_checkpoint() {
    for cancel in [false, true] {
        let tmp = tempdir().unwrap();
        let (from, to, store) = (
            tmp.path().join("big"),
            tmp.path().join("copy"),
            tmp.path().join("store"),
        );
        fs::write(&from, vec![b'n'; BIG]).unwrap();
        let controller = Controller::default();
        let mut context = Context::new(controller.clone())
            .with_recovery(Some(store.clone()))
            .on_progress(move |_, progress| {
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
        assert_eq!(names(tmp.path()), ["big", "store"]);
        assert_eq!(names(&store), [] as [&str; 0]);
    }
}

/// Nothing reports a lost connection here: the folder is just not there any more.
#[test(compio::test)]
async fn a_destination_that_goes_away_keeps_the_copy_until_it_is_back() {
    let shm = Path::new("/dev/shm");
    let _mount = destination::fault::MockMount::at(shm);
    let tmp = tempdir_in(shm).unwrap();
    let [from, to, away, store] = ["from", "to", "away", "store"].map(|name| tmp.path().join(name));
    for dir in [&from, &to] {
        fs::create_dir(dir).unwrap();
    }
    let items = ["a", "b"].map(|name| (from.join(name), to.join(name)));
    for (source, _) in &items {
        fs::write(source, "content").unwrap();
    }
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .on_progress({
            let (to, away) = (to.clone(), away.clone());
            move |_, progress| {
                if progress.files_done == 1 && to.exists() {
                    fs::rename(&to, &away).unwrap();
                }
            }
        });

    let error = context
        .recursive_copy_or_move(items.clone(), Method::Copy)
        .await
        .err()
        .expect("the folder is gone")
        .to_string();

    let kept = fl!("copy-kept-for-retry", error = "");
    let kept = kept.lines().last().unwrap();
    assert!(error.contains(kept), "{error}");
    let tree = tree_record(&store);
    assert_eq!(tree.journal.items, items);
    assert_eq!(tree.journal.mounts, [PathBuf::from("/dev/shm")]);
    // The first file was not saved yet, so it is not counted as copied for sure
    assert_eq!(tree.journal.copied(), 0);

    fs::rename(&away, &to).unwrap();
    let first = fs::metadata(&items[0].1).unwrap().ino();
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree);
    context
        .recursive_copy_or_move(items.clone(), Method::Copy)
        .await
        .unwrap();
    for (_, copy) in &items {
        assert_eq!(fs::read_to_string(copy).unwrap(), "content");
    }
    // What had arrived whole was not written again
    assert_eq!(fs::metadata(&items[0].1).unwrap().ino(), first);
    assert_eq!(names(&store), [] as [&str; 0]);
}

#[test(compio::test)]
async fn a_disconnect_while_saving_records_the_copy_but_not_a_move() {
    for moving in [false, true] {
        let tmp = tempdir().unwrap();
        let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
        fs::write(&from, "content").unwrap();
        let method = if moving {
            Method::Move {
                cross_device_copy: false,
            }
        } else {
            Method::Copy
        };
        let gone = Disconnect::at(Stage::Save, tmp.path());
        let result = Context::new(Controller::default())
            .with_recovery(Some(store.clone()))
            .recursive_copy_or_move([(from.clone(), to.clone())], method)
            .await;
        assert!(result.is_err() && gone.happened());
        drop(gone);

        if moving {
            assert!(!store.exists());
            assert!(from.exists());
            continue;
        }
        // Saving failed, so what arrived may be only the start
        fs::write(&to, "cont").unwrap();
        let tree = tree_record(&store);
        Context::new(Controller::default())
            .with_recovery(Some(store.clone()))
            .with_resumed(tree)
            .recursive_copy_or_move([(from, to.clone())], Method::Copy)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "content");
        assert_eq!(names(&store), [] as [&str; 0]);
    }
}

#[test(compio::test)]
async fn moves_replacements_and_small_files_get_no_checkpoint() {
    let (tmp, from, existing) = fixture();
    let store = tmp.path().join("store");
    let small = tmp.path().join("small");
    fs::write(&small, "little").unwrap();
    let moved = tmp.path().join("moved");
    let big = tmp.path().join("big");
    fs::write(&big, vec![b'n'; BIG]).unwrap();

    for (from, to, method) in [
        (from.clone(), existing.clone(), Method::Copy),
        (small, tmp.path().join("small copy"), Method::Copy),
        (
            big,
            moved.clone(),
            Method::Move {
                cross_device_copy: false,
            },
        ),
    ] {
        replacing_context(Controller::default())
            .with_recovery(Some(store.clone()))
            .recursive_copy_or_move([(from, to)], method)
            .await
            .unwrap();
    }

    assert!(!store.exists());
    assert_eq!(fs::read(existing).unwrap(), vec![b'n'; BIG]);
    assert!(moved.exists());
}

/// `<tmp>/src/a.txt` holding `BIG` bytes and `<tmp>/dst/a.txt` holding "old".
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
            reused: OnceCell::new(),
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
        let error = result.err().expect("the source open must fail").to_string();
        assert!(error.contains("for reading"), "{error}");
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
    CheckpointedCopy,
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
    Route::CheckpointedCopy,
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
    match route {
        Route::QuickMove => {
            let late = Cell::new(Some(late));
            let (renamed, pending) = crate::operation::rename_move_items(
                pairs,
                &mut MoveDestinations::default(),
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
        Route::CheckpointedCopy => {
            method = Method::Copy;
            let (late, to) = (Cell::new(Some(late)), to.to_path_buf());
            ctx = ctx
                .with_recovery(Some(from.with_file_name("store")))
                .on_progress(move |_, progress| {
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
        // A name held by a checkpoint is lost to the copy: see
        // `a_large_copy_that_loses_its_held_name_fails_and_leaves_the_other_file`
        if route == Route::CheckpointedCopy {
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
            let copies = matches!(route, Route::Copy | Route::CheckpointedCopy);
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
        // file of a checkpoint is looked up under the first name
        if matches!(route, Route::QuickMove | Route::CheckpointedCopy) {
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
            let path = to.display().to_string();
            let expected = if route == Route::CheckpointedCopy {
                fl!("copy-name-lost", path = path)
            } else {
                fl!("destination-name-taken", path = path)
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
            let [from, to, store] = ["from", "to", "store"].map(|n| tmp.path().join(n));
            fs::create_dir(&from).unwrap();
            fs::write(from.join("big"), vec![b'n'; BIG]).unwrap();
            let source = fs::metadata(from.join("big")).unwrap();
            let copy = to.join("big");
            let left = Rc::new(RefCell::new(None));
            let mut context = Context::new(Controller::default())
                .with_verify(verify)
                .with_recovery(Some(store.clone()))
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

            let path = copy.display().to_string();
            assert!(
                error.contains(&fl!("copy-name-lost", path = path)),
                "{what}: {error}"
            );
            let left = left.take().expect("the name was taken");
            assert_eq!(fs::read(&copy).unwrap(), left, "{what}");
            assert_eq!(names(&to), ["big"], "{what}");
            assert_eq!(names(&store), [] as [&str; 0], "{what}");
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
async fn a_cancelled_resume_leaves_no_claim_on_a_name_it_only_held() {
    let tmp = tempdir().unwrap();
    let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    let large = vec![b'n'; BIG];
    fs::write(from.join("big"), &large).unwrap();
    let items = vec![(from.clone(), to.clone())];
    drop(TreeRecord::create(&store, &items, false).unwrap());

    // Cancelled while the large file is copied, with its name held
    let controller = Controller::default();
    let mut context = Context::new(controller.clone())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store))
        .on_progress(move |_, progress| {
            if progress.current_bytes > 0 {
                controller.cancel();
            }
        });
    assert!(!matches!(
        context
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await,
        Ok(OpFlow::Continue)
    ));
    assert_eq!(names(&to), [] as [&str; 0]);
    // Then another program puts the start of the source there
    fs::write(to.join("big"), &large[..BIG / 2]).unwrap();

    let asked = Rc::new(Cell::new(0));
    let mut context = Context::new(Controller::default())
        .with_recovery(Some(store.clone()))
        .with_resumed(tree_record(&store))
        .on_replace({
            let asked = asked.clone();
            move |_, _| {
                asked.set(asked.get() + 1);
                Box::pin(async { ReplaceResult::Cancel })
            }
        });
    _ = context
        .recursive_copy_or_move(items.clone(), Method::Copy)
        .await;
    assert_eq!(asked.get(), 1);
    assert_eq!(fs::read(to.join("big")).unwrap(), &large[..BIG / 2]);

    let record = tree_checkpoint::all(&store).remove(0).path;
    assert_eq!(tree_checkpoint::discard(&record).unwrap(), None);
    assert_eq!(fs::read(to.join("big")).unwrap(), &large[..BIG / 2]);
    assert_eq!(names(&to), ["big"]);
    assert_eq!(names(&store), [] as [&str; 0]);
}

#[test(compio::test)]
async fn resuming_asks_before_replacing_a_file_that_took_a_held_name() {
    let tmp = tempdir().unwrap();
    let [from, to, store] = ["from", "to", "store"].map(|name| tmp.path().join(name));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    let large = vec![b'n'; BIG];
    // Placed there by another program: nothing, the start, the whole source, and a touch
    let taken = ["empty", "start", "same", "touched"];
    let items = taken
        .iter()
        .chain(&["last"])
        .map(|name| (from.join(name), to.join(name)))
        .collect::<Vec<_>>();
    let mut record = TreeRecord::create(&store, &items, false).unwrap();
    for (name, content) in [
        ("empty", &b""[..]),
        ("start", &large[..BIG / 2]),
        ("same", &large),
        ("touched", b""),
    ] {
        let (source, copy) = (from.join(name), to.join(name));
        fs::write(&source, &large).unwrap();
        record.holding(&source, &copy, &copy);
        drop(Checkpoint::create(&store, &source, &copy, false).unwrap());
        if name == "touched" {
            take_name(Taking::Touched, &copy);
        } else {
            let theirs = to.join("theirs");
            fs::write(&theirs, content).unwrap();
            fs::rename(&theirs, &copy).unwrap();
        }
    }
    fs::write(from.join("last"), "last").unwrap();
    drop(record);
    let contents = || taken.map(|name| fs::read(to.join(name)).unwrap());
    let before = contents();

    let resume = async |fail| {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let mut context = Context::new(Controller::default())
            .with_recovery(Some(store.clone()))
            .with_resumed(tree_record(&store))
            .on_replace({
                let asked = asked.clone();
                move |op, _| {
                    asked.borrow_mut().push(op.to.clone());
                    Box::pin(async { ReplaceResult::Skip(false) })
                }
            });
        context.fail_copy_after = fail;
        let result = context
            .recursive_copy_or_move(items.clone(), Method::Copy)
            .await;
        (result, asked.take())
    };
    // Stops at the last file, so that the record of the job stays
    let (result, asked) = resume(Some(1)).await;
    assert!(result.is_err());
    assert_eq!(
        asked,
        ["empty", "start", "touched"].map(|name| to.join(name))
    );
    assert_eq!(contents(), before);
    assert_eq!(copy_checkpoint::saved(&store), []);

    // Nothing there is the job's own now, also not the file that matched
    for name in taken {
        fs::write(from.join(name), "changed since").unwrap();
    }
    let (result, asked) = resume(None).await;
    result.unwrap();
    assert_eq!(asked, taken.map(|name| to.join(name)));
    assert_eq!(contents(), before);
    assert_eq!(fs::read_to_string(to.join("last")).unwrap(), "last");
    assert_eq!(names(&store), [] as [&str; 0]);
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
        assert!(matches!(error.kind, OperationErrorType::LeftBehind(_)));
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
    let GioCopyError::Controller(error) = op.gio_stopped(Some(Err(reply)), true) else {
        panic!("missing cancellation outcome");
    };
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
        let path = to.display().to_string();
        assert!(
            message.contains(&fl!("copy-not-created", path = path)),
            "{message}"
        );
        assert!(!to.exists());
        assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    }
}

/// A large copy that cannot remove its partial data names where it is.
#[test(compio::test)]
async fn a_failed_checkpointed_copy_names_partial_data_it_could_not_remove() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, from, to) = fixture();
    fs::remove_file(&to).unwrap();
    let folder = to.parent().unwrap().to_path_buf();
    let locked = folder.clone();
    let mut ctx = Context::new(Controller::default())
        .with_recovery(Some(tmp.path().join("store")))
        .on_progress(move |_, progress| {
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
    assert!(matches!(error.kind, OperationErrorType::LeftBehind(_)));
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
                let path = to.display().to_string();
                assert!(
                    error
                        .to_string()
                        .contains(&fl!("gio-copy-unsupported", path = path)),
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
        unconfirmed_gio(Box::new(GioCopyError::GLib(error))).is::<Unconfirmed>()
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
async fn replace_with_same_file_through_symlinked_directory_is_refused() {
    for method in [
        Method::Copy,
        Method::Move {
            cross_device_copy: false,
        },
    ] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.txt"), "precious").unwrap();
        let alias = tmp.path().join("alias");
        symlink(&dir, &alias).unwrap();

        let mut ctx = replacing_context(Controller::default());
        let result = ctx
            .recursive_copy_or_move([(dir.join("a.txt"), alias.join("a.txt"))], method)
            .await;

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "precious");
        assert_eq!(names(&dir), ["a.txt"]);
    }
}

#[test(compio::test)]
async fn replace_move_with_symlink_to_source_is_refused() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("source"), tmp.path().join("destination"));
    fs::write(&from, "precious").unwrap();
    symlink(&from, &to).unwrap();

    let result = move_interrupted(&from, &to, Controller::default(), || {}).await;

    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("are the same file")
    );
    assert_eq!(fs::read_to_string(&from).unwrap(), "precious");
    assert_eq!(fs::read_link(&to).unwrap(), from);
}

#[test(compio::test)]
async fn move_refuses_matching_symlinks_when_destination_points_through_source() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("a/report");
    let inner = tmp.path().join("a/b/report");
    let outer = tmp.path().join("a/b/c/report");
    fs::create_dir_all(outer.parent().unwrap()).unwrap();
    fs::write(tmp.path().join("report"), "original").unwrap();
    for link in [&from, &inner, &outer] {
        symlink("../report", link).unwrap();
    }

    for to in [&inner, &outer] {
        let moved = move_interrupted(&from, to, Controller::default(), || {}).await;
        assert!(
            moved
                .err()
                .unwrap()
                .to_string()
                .contains("are the same file")
        );
        assert_eq!(fs::read_to_string(to).unwrap(), "original");
        assert_eq!(fs::read_link(&from).unwrap(), Path::new("../report"));
    }
}

#[test(compio::test)]
async fn move_retry_refuses_a_symlink_alias_with_an_unavailable_referent() {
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
        assert!(
            retry
                .err()
                .unwrap()
                .to_string()
                .contains("are the same file")
        );
        assert_eq!(fs::read_link(from.join("link")).unwrap(), target);
        assert_eq!(fs::read_link(to.join("link")).unwrap(), target);
    }
}

#[test(compio::test)]
async fn move_refuses_matching_symlinks_when_parent_component_uses_source() {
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

        assert!(
            moved
                .err()
                .unwrap()
                .to_string()
                .contains("are the same file")
        );
        assert_eq!(fs::read_link(&from).unwrap(), target);
        assert_eq!(fs::read_link(&to).unwrap(), target);
        assert!(is_same_file(&to, &referent).unwrap());
    }
}

#[test(compio::test)]
async fn replace_with_same_inode_under_another_name_only_completes_a_move() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("source"), tmp.path().join("destination"));
    fs::write(&from, "contents").unwrap();
    fs::hard_link(&from, &to).unwrap();
    let inode = fs::metadata(&to).unwrap().ino();

    let copy = replacing_context(Controller::default())
        .recursive_copy_or_move([(from.clone(), to.clone())], Method::Copy)
        .await;
    assert!(
        copy.err()
            .unwrap()
            .to_string()
            .contains("are the same file")
    );
    assert_eq!(fs::read_to_string(&from).unwrap(), "contents");

    let moved = move_interrupted(&from, &to, Controller::default(), || {}).await;
    assert!(moved.is_ok_and(|flow| flow == OpFlow::Continue));
    assert_eq!(fs::metadata(&to).unwrap().ino(), inode);
    assert_eq!(fs::read_to_string(&to).unwrap(), "contents");
    assert_eq!(names(tmp.path()), ["destination"]);
}

#[test(compio::test)]
async fn move_refuses_reusing_hard_links_scheduled_for_cleanup() {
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
        assert!(moved.is_err());
        for tree in [&from, &to] {
            for dir in ["a", "b"] {
                assert_eq!(
                    fs::read_to_string(tree.join(dir).join("file")).unwrap(),
                    "original"
                );
                assert_eq!(names(&tree.join(dir)), ["file"]);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[ignore = "needs a case-insensitive TMPDIR"]
#[test(compio::test)]
async fn replace_move_refuses_case_alias() {
    let tmp = tempdir().unwrap();
    let (from, to) = (tmp.path().join("File"), tmp.path().join("file"));
    fs::write(&from, "precious").unwrap();
    assert!(
        to.try_exists().unwrap(),
        "the alias fixture requires a case-insensitive TMPDIR"
    );
    fs::hard_link(&from, tmp.path().join("other")).unwrap();
    assert!(is_same_file(&from, &to).unwrap());

    let moved = move_interrupted(&from, &to, Controller::default(), || {}).await;

    assert!(
        moved
            .err()
            .unwrap()
            .to_string()
            .contains("are the same file")
    );
    assert_eq!(fs::read_to_string(&from).unwrap(), "precious");
    assert_eq!(names(tmp.path()), ["File", "other"]);
}

#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored bind_mount"]
#[test(compio::test)]
async fn replace_move_refuses_file_bind_mount() {
    use std::process::Command;

    let (tmp, from, to) = fixture();
    fs::hard_link(&from, tmp.path().join("other")).unwrap();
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
    assert!(
        moved
            .err()
            .unwrap()
            .to_string()
            .contains("are the same file")
    );
    assert_eq!(fs::read(&from).unwrap(), vec![b'n'; BIG]);
    assert_untouched(&to);
}

#[test(compio::test)]
async fn replace_same_target_symlink_is_refused_when_move_is_planned_as_copy() {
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

    assert!(
        moved
            .err()
            .unwrap()
            .to_string()
            .contains("are the same file")
    );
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
    let (renamed, pending) =
        super::super::rename_move_items(pairs, &mut destinations, &controller, async |from, to| {
            compio::fs::rename(from, to).await
        })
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
                assert!(
                    result
                        .err()
                        .unwrap()
                        .to_string()
                        .contains(&staged.display().to_string())
                );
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

#[test(compio::test)]
async fn move_of_same_named_trees_retargets_a_recursive_collision() {
    let tmp = tempdir().unwrap();
    let [x, y, to] = ["x", "y", "to"].map(|dir| tmp.path().join(dir).join("d"));
    for (directory, content) in [(&x, "from x"), (&y, "from y"), (&to, "old")] {
        fs::create_dir_all(directory.join("sub")).unwrap();
        fs::write(directory.join("sub/f"), content).unwrap();
    }
    let asked = Cell::new(0);
    let mut ctx = Context::new(Controller::default()).on_replace(move |op, _| {
        assert_eq!(op.from, x.join("sub/f"));
        asked.set(asked.get() + 1);
        assert_eq!(asked.get(), 1);
        Box::pin(async { ReplaceResult::Replace(true) })
    });
    // Give both items the same resolved target, as with a name alias that appears
    // only after the first item in the recursive phase has written its output.
    let x = tmp.path().join("x/d");
    let flow = ctx
        .recursive_copy_or_move(
            [(x.clone(), to.clone()), (y.clone(), to.clone())],
            Method::Move {
                cross_device_copy: false,
            },
        )
        .await
        .unwrap();
    assert!(flow == OpFlow::Continue);
    assert_eq!(fs::read(to.join("sub/f")).unwrap(), b"from x");
    let sibling = to.with_file_name(format!("d ({} 1)", fl!("copy_noun")));
    assert_eq!(fs::read(sibling.join("sub/f")).unwrap(), b"from y");
    assert!(!x.exists() && !y.exists());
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
async fn move_retry_checks_whether_the_ancestor_merge_keeps_the_link_target_directory() {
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
            if keep_dir {
                assert!(result.unwrap() == OpFlow::Continue);
                assert!(names(&from).is_empty());
            } else {
                assert!(
                    result
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("are the same file")
                );
                assert_eq!(names(&from), ["link"]);
                assert_eq!(fs::read_link(from.join("link")).unwrap(), target);
            }
            assert_eq!(names(&to), ["d", "link"]);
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

    assert!(retry.err().unwrap().to_string().contains("kept the source"));
    assert_eq!(fs::read_to_string(&from).unwrap(), "newer");
    assert_eq!(fs::read(&to).unwrap(), vec![b'n'; BIG]);
}

#[test(compio::test)]
async fn move_retry_keeps_source_and_destination_after_a_swap_during_replace() {
    for apply_to_all in [false, true] {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("source");
        let to = tmp.path().join("destination");
        fs::write(&from, "original").unwrap();
        fs::hard_link(&from, &to).unwrap();
        let mut pairs = Vec::new();
        if apply_to_all {
            let first = tmp.path().join("first");
            let first_to = tmp.path().join("first-destination");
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

        assert!(
            retry
                .err()
                .unwrap()
                .to_string()
                .contains("hard-link pair changed")
        );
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
    assert_eq!(
        ctx.cleanup_entries.sibling_probes.load(Ordering::Relaxed),
        0
    );
    assert_eq!(names(tmp.path()), ["archive"]);
    let entries = names(&archive);
    assert_eq!(entries.len(), 1000);
    for name in entries {
        assert_eq!(fs::read_to_string(archive.join(&name)).unwrap(), name);
    }
}

#[test(compio::test)]
async fn move_retry_refuses_parent_retargeting_during_replace_or_cleanup() {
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

        assert!(retry.is_err());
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
    let path = to.display().to_string();
    let error = io::Error::from_raw_os_error(libc::ENOSPC).to_string();
    let expected = fl!("destination-save-failed", path = path, error = error);
    assert!(message.contains(&expected), "{message}");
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
            error.to_string().contains("kept the source"),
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
        assert!(message.contains(&to.display().to_string()), "{message}");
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
    let (_tmp, dst, from, to) = across_devices();
    let controller = Controller::default();
    let cancel = controller.clone();
    let tamper = Tamper::in_dir(dst.path(), move |_| cancel.cancel());

    let result = verifying_context(controller.clone())
        .recursive_copy_or_move([(from.clone(), to.clone())], MOVE)
        .await;
    drop(tamper);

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
