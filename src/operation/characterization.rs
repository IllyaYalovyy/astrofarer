//! Characterisation tests for file operations.
//!
//! These pin what `Operation::perform` does today, on disposable fixtures only. Where the
//! current behaviour is a known defect, the test says so with a `KNOWN DEFECT` comment; a later
//! fix should change that assertion rather than delete the test.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::futures::{StreamExt, future};
use tempfile::{TempDir, tempdir};
use test_log::test;
use tokio::sync::Mutex as TokioMutex;
use walkdir::WalkDir;

use super::destination::{Stage, fault::Disconnect};
use super::reader::throttle::Throttle;
#[cfg(target_os = "linux")]
use super::test_support::case_insensitive_drive;
use super::test_support::dir_on_another_device;
use super::{
    Controller, Operation, OperationError, OperationErrorType, OperationSelection, Password,
    ReplaceResult,
};
use crate::app::{DialogPage, Message};
use crate::archive::{ArchiveType, CompressionLevel, CompressionThreads};
use crate::fl;

type Selection = Result<OperationSelection, OperationError>;

struct Outcome {
    result: Selection,
    /// How many replace dialogs the operation asked for
    replace_requests: usize,
}

impl Outcome {
    fn ok(self) -> OperationSelection {
        match self.result {
            Ok(sel) => sel,
            Err(err) => panic!("operation failed: {err}"),
        }
    }

    fn err(self) -> String {
        match self.result {
            Ok(sel) => panic!("operation unexpectedly succeeded: {sel:?}"),
            Err(err) => err.to_string(),
        }
    }
}

async fn perform(op: Operation) -> Outcome {
    perform_with(op, ReplaceResult::Cancel).await
}

/// Perform `op`, answering every replace dialog with `reply`.
async fn perform_with(op: Operation, reply: ReplaceResult) -> Outcome {
    perform_controlled(op, reply, Controller::default()).await
}

/// Perform `op` under `controller`, answering every replace dialog with `reply`.
async fn perform_controlled(
    op: Operation,
    reply: ReplaceResult,
    controller: Controller,
) -> Outcome {
    perform_answering(op, controller, |_| reply).await
}

/// Perform `op` under `controller`, answering the replace dialog numbered `n` (from 0) with
/// `reply(n)`.
async fn perform_answering(
    op: Operation,
    controller: Controller,
    reply: impl Fn(usize) -> ReplaceResult,
) -> Outcome {
    let (tx, mut rx) = mpsc::channel(1);
    let run = async move { op.perform(&Arc::new(TokioMutex::new(tx)), controller).await };
    let answer = async move {
        let mut replace_requests = 0;
        while let Some(msg) = rx.next().await {
            match msg {
                Message::DialogPush(DialogPage::Replace { tx, .. }, _) => {
                    let reply = reply(replace_requests);
                    replace_requests += 1;
                    tx.send(reply).await.expect("replace reply should be sent");
                }
                _ => panic!("unexpected message from operation"),
            }
        }
        replace_requests
    };
    let (replace_requests, result) = future::join(answer, run).await;
    Outcome {
        result,
        replace_requests,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    File { data: Vec<u8>, mode: u32 },
    Dir,
    Link(PathBuf),
}

/// Record every entry below `root` (without following symlinks), keyed by relative path.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let rel = entry.path().strip_prefix(root).unwrap().to_path_buf();
            let file_type = entry.file_type();
            let value = if file_type.is_symlink() {
                Entry::Link(fs::read_link(entry.path()).unwrap())
            } else if file_type.is_dir() {
                Entry::Dir
            } else {
                Entry::File {
                    data: fs::read(entry.path()).unwrap(),
                    mode: mode(entry.path()),
                }
            };
            (rel, value)
        })
        .collect()
}

fn file(data: &str, mode: u32) -> Entry {
    Entry::File {
        data: data.as_bytes().to_vec(),
        mode,
    }
}

fn link(target: &str) -> Entry {
    Entry::Link(PathBuf::from(target))
}

/// Permission bits of the entry itself (not its symlink target).
fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn write(path: &Path, data: &str, mode: u32) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).unwrap().file_type().is_symlink()
}

/// Makes a directory read-only for the lifetime of the guard.
struct ReadOnly(PathBuf);

impl ReadOnly {
    /// Returns `None` when the process may write to read-only directories anyway (e.g. root),
    /// in which case a read-only scenario cannot be exercised.
    fn new(dir: &Path) -> Option<Self> {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
        let guard = Self(dir.to_path_buf());
        let probe = dir.join(".read-only-probe");
        if fs::File::create(&probe).is_ok() {
            fs::remove_file(probe).unwrap();
            return None;
        }
        Some(guard)
    }
}

impl Drop for ReadOnly {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

macro_rules! read_only {
    ($dir:expr) => {
        let Some(_read_only) = ReadOnly::new($dir) else {
            eprintln!("skipped: read-only directories are writable for this user");
            return;
        };
    };
}

fn move_op(paths: &[&Path], to: &Path) -> Operation {
    Operation::Move {
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        to: to.to_path_buf(),
        cross_device_copy: false,
        verify: false,
    }
}

fn rename_op(from: &Path, to: &Path) -> Operation {
    Operation::Rename {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
    }
}

/// `<tmp>/src` and `<tmp>/dst`, both existing.
fn src_dst() -> (TempDir, PathBuf, PathBuf) {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    (tmp, src, dst)
}

// ---------------------------------------------------------------------------------------------
// Move (same device)
// ---------------------------------------------------------------------------------------------

#[test(compio::test)]
async fn move_file_into_directory() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "alpha", 0o640);

    let out = perform(move_op(&[&src.join("a.txt")], &dst)).await;
    assert_eq!(out.replace_requests, 0);
    let sel = out.ok();

    assert!(!src.join("a.txt").exists());
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "alpha");
    assert_eq!(mode(&dst.join("a.txt")), 0o640);
    // KNOWN DEFECT: when the move is a plain rename, nothing is reported for selection, so the
    // moved item is not selected at its destination.
    assert!(sel.ignored.is_empty());
    assert!(sel.selected.is_empty());
}

#[test(compio::test)]
async fn move_directory_tree_keeps_contents_modes_and_symlinks() {
    let (_tmp, src, dst) = src_dst();
    let tree = src.join("tree");
    fs::create_dir_all(tree.join("nested/empty")).unwrap();
    write(&tree.join("top.txt"), "top", 0o644);
    write(&tree.join("nested/run.sh"), "#!/bin/sh\n", 0o755);
    symlink("nested/run.sh", tree.join("rel-link")).unwrap();
    symlink("does-not-exist", tree.join("dangling")).unwrap();
    let before = snapshot(&tree);

    let sel = perform(move_op(&[&tree], &dst)).await.ok();

    assert!(!tree.exists());
    let moved = dst.join("tree");
    assert_eq!(snapshot(&moved), before);
    assert_eq!(before[Path::new("rel-link")], link("nested/run.sh"));
    assert_eq!(
        before[Path::new("nested/run.sh")],
        file("#!/bin/sh\n", 0o755)
    );
    assert!(is_symlink(&moved.join("dangling")));
    // Same rename fast path as above: no selection is reported.
    assert!(sel.ignored.is_empty() && sel.selected.is_empty());
}

#[test(compio::test)]
async fn move_several_items_in_one_operation() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("one"), "1", 0o644);
    write(&src.join("two"), "2", 0o644);

    let sel = perform(move_op(&[&src.join("one"), &src.join("two")], &dst))
        .await
        .ok();

    assert!(snapshot(&src).is_empty());
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from("one"), file("1", 0o644)),
            (PathBuf::from("two"), file("2", 0o644)),
        ])
    );
    assert!(sel.ignored.is_empty() && sel.selected.is_empty());
}

/// A folder and an item inside it, a duplicate, and sibling folders whose names share a prefix
fn overlap_fixture(src: &Path) -> [PathBuf; 5] {
    let report = src.join("report");
    fs::create_dir_all(report.join("2026/q4")).unwrap();
    write(&report.join("2026/q4/sales.txt"), "sales", 0o644);
    fs::create_dir(src.join("reports")).unwrap();
    write(&src.join("reports/old.txt"), "old", 0o644);
    write(&src.join("unrelated.txt"), "keep", 0o644);
    [
        src.join("unrelated.txt"),
        report.clone(),
        report.join("2026/q4/sales.txt"),
        report.join("2026"),
        src.join("reports"),
    ]
}

/// Move each overlapping selection from `src` to `dst` and check that it is refused with
/// nothing changed, then that `report` and `reports` still move together.
async fn assert_overlapping_moves_are_refused(src: &Path, dst: &Path) {
    let [unrelated, report, file, subfolder, reports] = overlap_fixture(src);
    let (src_before, dst_before) = (snapshot(src), snapshot(dst));
    let inside = |path: &Path, folder: &Path| {
        fl!(
            "move-selected-inside",
            path = path.display().to_string(),
            folder = folder.display().to_string()
        )
    };
    let twice = fl!(
        "move-selected-twice",
        path = unrelated.display().to_string()
    );
    let cases = [
        (
            vec![unrelated.as_path(), &report, &file],
            inside(&file, &report),
        ),
        (
            vec![unrelated.as_path(), &file, &report],
            inside(&file, &report),
        ),
        (
            vec![unrelated.as_path(), &subfolder, &report],
            inside(&subfolder, &report),
        ),
        (
            vec![report.as_path(), &unrelated, &reports, &subfolder],
            inside(&subfolder, &report),
        ),
        (vec![unrelated.as_path(), &reports, &unrelated], twice),
    ];
    for (paths, expected) in cases {
        let out = perform(move_op(&paths, dst)).await;
        assert_eq!(out.replace_requests, 0);
        assert_eq!(out.err(), expected, "{paths:?}");
        assert_eq!(snapshot(src), src_before, "{paths:?}");
        assert_eq!(snapshot(dst), dst_before, "{paths:?}");
    }

    perform(move_op(&[&report, &reports], dst)).await.ok();
    assert_eq!(
        fs::read_to_string(dst.join("report/2026/q4/sales.txt")).unwrap(),
        "sales"
    );
    assert_eq!(
        fs::read_to_string(dst.join("reports/old.txt")).unwrap(),
        "old"
    );
    assert_eq!(
        snapshot(src).into_keys().collect::<Vec<_>>(),
        [PathBuf::from("unrelated.txt")]
    );
}

#[test(compio::test)]
async fn drag_on_the_same_drive_refuses_an_overlap_where_a_file_has_the_folder_name() {
    let (_tmp, src, dst) = src_dst();
    let [notes, report, sales, ..] = overlap_fixture(&src);
    write(&dst.join("report"), "other", 0o644);
    let (src_before, dst_before) = (snapshot(&src), snapshot(&dst));

    let out = perform(Operation::Move {
        paths: vec![notes, report.clone(), sales.clone()],
        to: dst.clone(),
        cross_device_copy: true,
        verify: false,
    })
    .await;

    assert_eq!(out.replace_requests, 0);
    let expected = fl!(
        "move-selected-inside",
        path = sales.display().to_string(),
        folder = report.display().to_string()
    );
    assert_eq!(out.err(), expected);
    assert_eq!(snapshot(&src), src_before);
    assert_eq!(snapshot(&dst), dst_before);
}

#[test(compio::test)]
async fn move_refuses_a_folder_selected_with_items_inside_it() {
    let (_tmp, src, dst) = src_dst();
    assert_overlapping_moves_are_refused(&src, &dst).await;
}

#[test(compio::test)]
async fn move_by_copying_refuses_a_folder_selected_with_items_inside_it() {
    let (_tmp, src, _) = src_dst();
    let dst = dir_on_another_device(&src);
    assert_overlapping_moves_are_refused(&src, dst.path()).await;
}

#[test(compio::test)]
async fn drag_to_another_device_still_copies_a_folder_and_an_item_inside_it() {
    let (_tmp, src, _) = src_dst();
    let dst = dir_on_another_device(&src);
    let [_, report, file, ..] = overlap_fixture(&src);
    let before = snapshot(&src);

    // A drag without a key copies across devices and keeps the originals
    let op = Operation::Move {
        paths: vec![report, file],
        to: dst.path().to_path_buf(),
        cross_device_copy: true,
        verify: false,
    };
    perform(op).await.ok();

    assert_eq!(snapshot(&src), before);
    let copied = |path: &str| fs::read_to_string(dst.path().join(path)).unwrap();
    assert_eq!(copied("sales.txt"), "sales");
    assert_eq!(copied("report/2026/q4/sales.txt"), "sales");
}

#[test(compio::test)]
async fn copy_of_a_folder_with_an_item_inside_it_still_copies_both() {
    let (_tmp, src, dst) = src_dst();
    let [_, report, file, ..] = overlap_fixture(&src);
    let before = snapshot(&src);

    perform(copy_op(&[&report, &file], &dst)).await.ok();

    assert_eq!(snapshot(&src), before);
    assert_eq!(fs::read_to_string(dst.join("sales.txt")).unwrap(), "sales");
    assert_eq!(
        fs::read_to_string(dst.join("report/2026/q4/sales.txt")).unwrap(),
        "sales"
    );
}

#[test(compio::test)]
async fn move_into_own_parent_changes_nothing() {
    let (_tmp, src, _dst) = src_dst();
    write(&src.join("a.txt"), "alpha", 0o644);
    let before = snapshot(&src);

    let out = perform(move_op(&[&src.join("a.txt")], &src)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    assert_eq!(snapshot(&src), before);
}

#[test(compio::test)]
async fn move_missing_source_fails_and_leaves_destination_alone() {
    let (_tmp, src, dst) = src_dst();
    write(&dst.join("keep"), "keep", 0o644);
    let before = snapshot(&dst);

    let msg = perform(move_op(&[&src.join("missing")], &dst)).await.err();

    // The rename fails, then the recursive fallback fails while listing the missing source.
    let expected = fl!(
        "step-read",
        name = "missing",
        cause = "No such file or directory"
    );
    assert_eq!(msg, expected);
    assert_eq!(snapshot(&dst), before);
}

#[test(compio::test)]
async fn move_into_read_only_destination_fails_and_keeps_source() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "alpha", 0o644);
    fs::create_dir_all(src.join("dir")).unwrap();
    write(&src.join("dir/b.txt"), "beta", 0o644);
    let before = snapshot(&src);
    read_only!(&dst);

    let file_msg = perform(move_op(&[&src.join("a.txt")], &dst)).await.err();
    let dir_msg = perform(move_op(&[&src.join("dir")], &dst)).await.err();

    assert!(file_msg.contains("Permission denied"), "{file_msg}");
    assert!(dir_msg.contains("Permission denied"), "{dir_msg}");
    assert_eq!(snapshot(&src), before);
    assert!(snapshot(&dst).is_empty());
}

#[test(compio::test)]
async fn move_onto_existing_file_cancel_leaves_both_untouched() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "new", 0o644);
    write(&dst.join("a.txt"), "old", 0o644);

    let out = perform_with(move_op(&[&src.join("a.txt")], &dst), ReplaceResult::Cancel).await;
    assert_eq!(out.replace_requests, 1);
    assert_eq!(out.err(), fl!("cancelled"));

    assert_eq!(fs::read_to_string(src.join("a.txt")).unwrap(), "new");
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
}

#[test(compio::test)]
async fn move_onto_existing_file_replace_overwrites_destination() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "new", 0o644);
    write(&dst.join("a.txt"), "old", 0o644);

    let out = perform_with(
        move_op(&[&src.join("a.txt")], &dst),
        ReplaceResult::Replace(false),
    )
    .await;
    assert_eq!(out.replace_requests, 1);
    let sel = out.ok();

    assert!(!src.join("a.txt").exists());
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "new");
    // KNOWN DEFECT: the destination is listed twice (once for the move and once for the removal
    // of the source), so selection receives a duplicate path.
    assert_eq!(sel.ignored, vec![src.join("a.txt")]);
    assert_eq!(sel.selected, vec![dst.join("a.txt"), dst.join("a.txt")]);
}

#[test(compio::test)]
async fn move_onto_existing_file_skip_keeps_both() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "new", 0o644);
    write(&dst.join("a.txt"), "old", 0o644);

    let out = perform_with(
        move_op(&[&src.join("a.txt")], &dst),
        ReplaceResult::Skip(false),
    )
    .await;
    assert_eq!(out.replace_requests, 1);
    out.ok();

    assert_eq!(fs::read_to_string(src.join("a.txt")).unwrap(), "new");
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
}

#[test(compio::test)]
async fn move_onto_dangling_link_offers_replace_and_skip() {
    for (target, replace) in ["missing", "plain/child"]
        .into_iter()
        .flat_map(|target| [(target, true), (target, false)])
    {
        let (_tmp, src, dst) = src_dst();
        let from = src.join("a");
        let to = dst.join("a");
        write(&from, "incoming", 0o644);
        write(&dst.join("plain"), "regular file", 0o644);
        symlink(target, &to).unwrap();
        let answer = if replace {
            ReplaceResult::Replace(false)
        } else {
            ReplaceResult::Skip(false)
        };
        let out = perform_with(move_op(&[&from], &dst), answer).await;
        assert_eq!(out.replace_requests, 1);
        out.ok();
        if replace {
            assert!(!from.exists());
            assert_eq!(
                snapshot(&dst),
                BTreeMap::from([
                    ("a".into(), file("incoming", 0o644)),
                    ("plain".into(), file("regular file", 0o644)),
                ])
            );
        } else {
            assert_eq!(fs::read(&from).unwrap(), b"incoming");
            assert_eq!(fs::read_link(&to).unwrap(), Path::new(target));
            assert_eq!(
                fs::read_to_string(dst.join("plain")).unwrap(),
                "regular file"
            );
        }
        assert!(!dst.join("missing").exists());
    }
}

/// The desktop's file service used to delete the link without asking.
#[test(compio::test)]
async fn copy_onto_dangling_link_asks_and_keeps_it_unless_replaced() {
    for answer in [
        ReplaceResult::Replace(false),
        ReplaceResult::Skip(false),
        ReplaceResult::KeepBoth(false),
    ] {
        let (_tmp, src, dst) = src_dst();
        write(&src.join("a"), "incoming", 0o644);
        symlink("missing", dst.join("a")).unwrap();

        let out = perform_with(copy_op(&[&src.join("a")], &dst), answer).await;
        assert_eq!(out.replace_requests, 1);
        out.ok();

        let copy = match answer {
            ReplaceResult::Replace(_) => Some(dst.join("a")),
            ReplaceResult::KeepBoth(false) => Some(dst.join(numbered("a", None))),
            _ => None,
        };
        if !matches!(answer, ReplaceResult::Replace(_)) {
            assert_eq!(fs::read_link(dst.join("a")).unwrap(), Path::new("missing"));
        }
        if let Some(copy) = copy {
            assert!(!copy.is_symlink());
            assert_eq!(fs::read(copy).unwrap(), b"incoming");
        }
        assert_eq!(fs::read(src.join("a")).unwrap(), b"incoming");
    }
}

/// Old archives, drives and other systems leave names that are not Unicode text.
#[test(compio::test)]
async fn conflicts_between_names_that_are_not_utf8_are_asked_and_answered() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let name = OsStr::from_bytes(b"caf\xe9.txt");
    let mut numbered = OsStr::from_bytes(b"caf\xe9").to_owned();
    numbered.push(format!(" ({} 1).txt", fl!("copy_noun")));
    for (op, moving) in [
        (copy_op as fn(&[&Path], &Path) -> _, false),
        (move_op, true),
    ] {
        for answer in [
            ReplaceResult::Replace(false),
            ReplaceResult::KeepBoth(false),
            ReplaceResult::Skip(false),
            ReplaceResult::Cancel,
        ] {
            let (_tmp, src, dst) = src_dst();
            write(&src.join(name), "new", 0o644);
            write(&dst.join(name), "old", 0o644);

            let out = perform_with(op(&[&src.join(name)], &dst), answer).await;
            assert_eq!(out.replace_requests, 1, "{answer:?}");
            if answer == ReplaceResult::Cancel {
                assert_eq!(out.err(), fl!("cancelled"));
            } else {
                out.ok();
            }

            let replaced = answer == ReplaceResult::Replace(false);
            let kept_both = answer == ReplaceResult::KeepBoth(false);
            let old = if replaced { "new" } else { "old" };
            let mut expected = BTreeMap::from([(PathBuf::from(name), file(old, 0o644))]);
            if kept_both {
                expected.insert(PathBuf::from(&numbered), file("new", 0o644));
            }
            assert_eq!(snapshot(&dst), expected, "{answer:?}");
            assert_eq!(
                src.join(name).exists(),
                !moving || !(replaced || kept_both),
                "{answer:?}"
            );
        }
    }
}

/// Folders merge, so the names inside them meet without ever being selected.
#[test(compio::test)]
async fn merged_folders_ask_about_names_that_are_not_utf8_and_apply_to_all() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let names = [b"caf\xe9", b"na\xefv"].map(|name| Path::new("d").join(OsStr::from_bytes(name)));
    for op in [copy_op, move_op] {
        let (_tmp, src, dst) = src_dst();
        for (dir, content) in [(&src, "new"), (&dst, "old")] {
            fs::create_dir(dir.join("d")).unwrap();
            for name in &names {
                write(&dir.join(name), content, 0o644);
            }
        }

        let out = perform_with(op(&[&src.join("d")], &dst), ReplaceResult::Replace(true)).await;
        assert_eq!(out.replace_requests, 1);
        out.ok();

        for name in &names {
            assert_eq!(fs::read(dst.join(name)).unwrap(), b"new", "{name:?}");
        }
    }
}

#[test(compio::test)]
async fn move_onto_existing_file_keep_both_adds_numbered_copy() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "new", 0o644);
    write(&dst.join("a.txt"), "old", 0o644);

    let out = perform_with(
        move_op(&[&src.join("a.txt")], &dst),
        ReplaceResult::KeepBoth(false),
    )
    .await;
    assert_eq!(out.replace_requests, 1);
    out.ok();

    let copy = dst.join(format!("a ({} 1).txt", fl!("copy_noun")));
    assert!(!src.join("a.txt").exists());
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "old");
    assert_eq!(fs::read_to_string(copy).unwrap(), "new");
}

#[test(compio::test)]
async fn move_directory_onto_existing_directory_merges_with_replace() {
    let (_tmp, src, dst) = src_dst();
    let from = src.join("d");
    let to = dst.join("d");
    fs::create_dir_all(from.join("sub")).unwrap();
    fs::create_dir_all(&to).unwrap();
    write(&from.join("clash.txt"), "from", 0o644);
    write(&from.join("only-from.txt"), "from-only", 0o644);
    write(&from.join("sub/deep.txt"), "deep", 0o644);
    symlink("only-from.txt", from.join("link")).unwrap();
    write(&to.join("clash.txt"), "to", 0o644);
    write(&to.join("only-to.txt"), "to-only", 0o644);

    let out = perform_with(move_op(&[&from], &dst), ReplaceResult::Replace(true)).await;
    assert_eq!(out.replace_requests, 1);
    out.ok();

    assert!(!from.exists(), "source directory is cleaned up");
    assert_eq!(
        snapshot(&to),
        BTreeMap::from([
            (PathBuf::from("clash.txt"), file("from", 0o644)),
            (PathBuf::from("only-from.txt"), file("from-only", 0o644)),
            (PathBuf::from("only-to.txt"), file("to-only", 0o644)),
            (PathBuf::from("link"), link("only-from.txt")),
            (PathBuf::from("sub"), Entry::Dir),
            (PathBuf::from("sub/deep.txt"), file("deep", 0o644)),
        ])
    );
}

#[test(compio::test)]
async fn move_replaces_destination_symlinks_to_a_sibling_in_the_source_tree() {
    let (_tmp, src, dst) = src_dst();
    let from = src.join("tree");
    let to = dst.join("tree");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    write(&from.join("a"), "first", 0o644);
    write(&from.join("b"), "second", 0o644);
    symlink("a", from.join("link")).unwrap();
    for name in ["a", "link"] {
        symlink("../../src/tree/b", to.join(name)).unwrap();
        assert_eq!(fs::read_to_string(to.join(name)).unwrap(), "second");
    }
    let expected = snapshot(&from);

    let out = perform_with(move_op(&[&from], &dst), ReplaceResult::Replace(false)).await;

    assert_eq!(out.replace_requests, 2);
    out.ok();
    assert!(!from.exists());
    assert_eq!(snapshot(&to), expected);
}

#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored bind_mount"]
#[test(compio::test)]
async fn move_drag_keeps_source_files_and_symlinks_across_a_bind_mount() {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    let (tmp, src, dst) = src_dst();
    let backing = tmp.path().join("backing");
    let from = src.join("item");
    fs::create_dir(&backing).unwrap();
    write(&from, "original", 0o644);
    let inode = fs::metadata(&from).unwrap().ino();
    fs::hard_link(&from, backing.join("item")).unwrap();
    let target = tmp.path().join("referent");
    write(&target, "external", 0o644);
    let source_link = src.join("link");
    let fresh_link = src.join("fresh");
    symlink(&target, &source_link).unwrap();
    symlink(&target, &fresh_link).unwrap();
    symlink(&target, backing.join("link")).unwrap();
    let link_inode = fs::symlink_metadata(backing.join("link")).unwrap().ino();
    assert!(
        Command::new("mount")
            .arg("--bind")
            .args([&backing, &dst])
            .status()
            .unwrap()
            .success()
    );
    let prior_destination = fs::metadata(dst.join("item"));
    let out = perform_with(
        Operation::Move {
            paths: vec![from.clone(), source_link.clone(), fresh_link.clone()],
            to: dst.clone(),
            cross_device_copy: true,
            verify: false,
        },
        ReplaceResult::Replace(false),
    )
    .await;
    assert!(Command::new("umount").arg(&dst).status().unwrap().success());

    assert_eq!(prior_destination.unwrap().ino(), inode);
    assert_eq!(out.replace_requests, 2);
    out.ok();
    assert_eq!(fs::metadata(&from).unwrap().ino(), inode);
    assert_eq!(fs::read_to_string(&from).unwrap(), "original");
    assert_ne!(fs::metadata(backing.join("item")).unwrap().ino(), inode);
    assert_eq!(fs::read_link(&source_link).unwrap(), target);
    assert_eq!(fs::read_link(&fresh_link).unwrap(), target);
    assert_eq!(
        fs::symlink_metadata(backing.join("link")).unwrap().ino(),
        link_inode
    );
    assert_eq!(
        snapshot(&backing),
        BTreeMap::from([
            (PathBuf::from("item"), file("original", 0o644)),
            (PathBuf::from("link"), Entry::Link(target.clone())),
            (PathBuf::from("fresh"), Entry::Link(target.clone())),
        ])
    );
}

#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored bind_mount"]
#[test(compio::test)]
async fn drag_across_a_bind_mount_copies_a_folder_and_an_item_inside_it() {
    use std::process::Command;

    let (tmp, src, dst) = src_dst();
    let backing = tmp.path().join("backing");
    fs::create_dir(&backing).unwrap();
    let [_, report, sales, ..] = overlap_fixture(&src);
    let before = snapshot(&src);
    let mount = |args: &[&Path]| Command::new(args[0]).args(&args[1..]).status().unwrap();
    assert!(mount(&[Path::new("mount"), Path::new("--bind"), &backing, &dst]).success());
    let moved = |cross_device_copy| Operation::Move {
        paths: vec![report.clone(), sales.clone()],
        to: dst.clone(),
        cross_device_copy,
        verify: false,
    };

    let refused = perform(moved(false)).await;
    let unchanged = (snapshot(&src), snapshot(&dst));
    // A drag without a key copies to another mount and keeps the originals
    let dragged = perform(moved(true)).await;
    let copied = snapshot(&dst);
    assert!(mount(&[Path::new("umount"), &dst]).success());

    let expected = fl!(
        "move-selected-inside",
        path = sales.display().to_string(),
        folder = report.display().to_string()
    );
    assert_eq!(refused.err(), expected);
    assert_eq!(unchanged.0, before);
    assert!(unchanged.1.is_empty());
    dragged.ok();
    assert_eq!(snapshot(&src), before);
    assert_eq!(copied[Path::new("sales.txt")], file("sales", 0o644));
    assert_eq!(
        copied[Path::new("report/2026/q4/sales.txt")],
        file("sales", 0o644)
    );

    // A file named like the folder at the other mount is a conflict, not an overlap
    let (occupied, held) = (tmp.path().join("occupied"), tmp.path().join("held"));
    fs::create_dir(&occupied).unwrap();
    fs::create_dir(&held).unwrap();
    write(&held.join("report"), "other", 0o644);
    assert!(mount(&[Path::new("mount"), Path::new("--bind"), &held, &occupied]).success());
    let out = perform(Operation::Move {
        paths: vec![report.clone(), sales.clone()],
        to: occupied.clone(),
        cross_device_copy: true,
        verify: false,
    })
    .await;
    assert!(mount(&[Path::new("umount"), &occupied]).success());

    // The copy stops at that file, as it does without the overlap
    let err = out.err();
    assert!(err.contains("File exists"), "{err}");
    assert_eq!(snapshot(&src), before);
    assert_eq!(fs::read_to_string(held.join("report")).unwrap(), "other");
}

#[test(compio::test)]
async fn move_uses_a_hard_link_destination_vacated_by_its_own_cleanup() {
    use std::os::unix::fs::MetadataExt;

    let tmp = tempdir().unwrap();
    let dst = tmp.path().join("out");
    let from = dst.join("d/d");
    fs::create_dir_all(from.join("d")).unwrap();
    write(&from.join("f"), "original", 0o644);
    fs::hard_link(from.join("f"), from.join("d/f")).unwrap();
    let inode = fs::metadata(from.join("f")).unwrap().ino();

    let out = perform_with(move_op(&[&from], &dst), ReplaceResult::Replace(false)).await;

    assert_eq!(out.replace_requests, 0);
    out.ok();
    for path in [dst.join("d/f"), from.join("f")] {
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        assert_eq!(fs::metadata(path).unwrap().ino(), inode);
    }
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from("d"), Entry::Dir),
            (PathBuf::from("d/f"), file("original", 0o644)),
            (PathBuf::from("d/d"), Entry::Dir),
            (PathBuf::from("d/d/f"), file("original", 0o644)),
        ])
    );
}

#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored bind_mount"]
#[test(compio::test)]
async fn move_drag_keeps_a_folder_with_a_link_into_its_source_across_a_bind_mount() {
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;

    let (tmp, src, dst) = src_dst();
    let backing = tmp.path().join("backing");
    let from = src.join("tree");
    let to = backing.join("tree");
    fs::create_dir(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    let target = from.join("missing");
    symlink(&target, from.join("link")).unwrap();
    symlink(&target, to.join("link")).unwrap();
    let from_inode = fs::symlink_metadata(from.join("link")).unwrap().ino();
    let to_inode = fs::symlink_metadata(to.join("link")).unwrap().ino();
    assert_ne!(from_inode, to_inode);
    assert!(
        Command::new("mount")
            .arg("--bind")
            .args([&backing, &dst])
            .status()
            .unwrap()
            .success()
    );
    let out = perform_with(
        Operation::Move {
            paths: vec![from.clone()],
            to: dst.clone(),
            cross_device_copy: true,
            verify: false,
        },
        ReplaceResult::Replace(false),
    )
    .await;
    assert!(Command::new("umount").arg(&dst).status().unwrap().success());

    assert_eq!(out.replace_requests, 1);
    out.ok();
    let expected = BTreeMap::from([(PathBuf::from("link"), Entry::Link(target))]);
    assert_eq!(snapshot(&from), expected);
    assert_eq!(snapshot(&to), expected);
    assert_eq!(
        fs::symlink_metadata(from.join("link")).unwrap().ino(),
        from_inode
    );
    assert_eq!(
        fs::symlink_metadata(to.join("link")).unwrap().ino(),
        to_inode
    );
}

#[test(compio::test)]
async fn move_retry_offers_replace_for_directory_and_dangling_symlinks() {
    let (_tmp, src, dst) = src_dst();
    let from = src.join("tree");
    let to = dst.join("tree");
    for tree in [&from, &to] {
        fs::create_dir_all(tree.join("folder")).unwrap();
        symlink("folder", tree.join("directory-link")).unwrap();
        symlink("missing", tree.join("dangling-link")).unwrap();
    }
    let expected = snapshot(&from);

    let out = perform_with(move_op(&[&from], &dst), ReplaceResult::Replace(false)).await;
    assert_eq!(out.replace_requests, 2);
    out.ok();
    assert!(!from.exists());
    assert_eq!(snapshot(&to), expected);
}

#[test(compio::test)]
async fn move_retry_shows_replace_for_a_symlink_to_an_unopened_fifo() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    // A regression can block the executor in open(2). Bound the fixture from another process.
    const CHILD: &str = "ASTROFARER_TEST_FIFO_MOVE_RETRY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let root = tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "operation::characterization::move_retry_shows_replace_for_a_symlink_to_an_unopened_fifo",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("TMPDIR", root.path())
            .spawn()
            .unwrap();
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => break result,
            }
        };
        if !matches!(status, Ok(Some(_))) {
            _ = child.kill();
            _ = child.wait();
        }
        assert!(
            status
                .unwrap()
                .expect("move retry blocked on the FIFO")
                .success()
        );
        return;
    }

    let (tmp, src, dst) = src_dst();
    let from = src.join("tree");
    let to = dst.join("tree");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    let fifo = tmp.path().join("external-fifo");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the path is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let source = from.join("launcher.desktop");
    let target = to.join("launcher.desktop");
    symlink(&fifo, &source).unwrap();

    let interrupted = Disconnect::at(Stage::Save, &dst);
    assert!(perform(move_op(&[&from], &dst)).await.result.is_err());
    assert!(interrupted.happened());
    drop(interrupted);
    assert_eq!(fs::read_link(&source).unwrap(), fifo);
    assert_eq!(fs::read_link(&target).unwrap(), fifo);
    let inode = fs::symlink_metadata(&target).unwrap().ino();

    let (tx, mut rx) = mpsc::channel(1);
    let op = move_op(&[&from], &dst);
    let run = async move {
        op.perform(&Arc::new(TokioMutex::new(tx)), Controller::default())
            .await
    };
    let answer = async {
        let Some(Message::DialogPush(
            DialogPage::Replace {
                from,
                to,
                from_link_target,
                to_link_target,
                tx,
                ..
            },
            _,
        )) = rx.next().await
        else {
            panic!("retry did not offer Replace");
        };
        assert_eq!(from_link_target.as_deref(), Some(fifo.as_path()));
        assert_eq!(to_link_target.as_deref(), Some(fifo.as_path()));
        for (item, path) in [(&from, &source), (&to, &target)] {
            assert_eq!(item.path_opt(), Some(path));
            assert!(item.file_metadata().unwrap().is_symlink());
            assert_eq!(item.mime, "inode/symlink");
        }
        tx.send(ReplaceResult::Replace(false)).await.unwrap();
        assert!(rx.next().await.is_none());
    };
    let (result, _) = future::join(run, answer).await;
    result.unwrap();
    assert!(!from.exists());
    assert_eq!(fs::symlink_metadata(target).unwrap().ino(), inode);
    assert_eq!(
        snapshot(&to),
        BTreeMap::from([(PathBuf::from("launcher.desktop"), Entry::Link(fifo.clone()))])
    );
    assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
}

#[test(compio::test)]
async fn move_replaces_a_link_to_its_dangling_source() {
    let (_tmp, src, dst) = src_dst();
    let from = src.join("item");
    let to = dst.join("item");
    symlink("missing", &from).unwrap();
    symlink(&from, &to).unwrap();

    let out = perform_with(move_op(&[&from], &dst), ReplaceResult::Replace(false)).await;

    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert!(snapshot(&src).is_empty());
    assert_eq!(fs::read_link(&to).unwrap(), Path::new("missing"));
}

/// The first folder is renamed as a whole, and a link makes the second one meet it there.
#[test(compio::test)]
async fn files_of_a_renamed_folder_are_each_asked_about_after_replace_all() {
    let (_tmp, src, dst) = src_dst();
    for folder in ["a", "b"] {
        fs::create_dir(src.join(folder)).unwrap();
        for name in ["f", "g"] {
            write(&src.join(folder).join(name), folder, 0o644);
        }
    }
    symlink("a", dst.join("b")).unwrap();

    let op = move_op(&[&src.join("a"), &src.join("b")], &dst);
    let out = perform_with(op, ReplaceResult::Replace(true)).await;

    assert_eq!(out.replace_requests, 2);
    out.ok();
    assert!(snapshot(&src).is_empty());
    for name in ["f", "g"] {
        assert_eq!(fs::read(dst.join("a").join(name)).unwrap(), b"b");
    }
}

#[test(compio::test)]
async fn a_folder_moved_into_itself_through_a_link_stays_whole_and_the_others_go_on() {
    let (tmp, src, dst) = src_dst();
    let tree = src.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    write(&tree.join("f"), "f", 0o644);
    write(&dst.join("other"), "other", 0o644);
    let alias = tmp.path().join("alias");
    symlink(tree.join("sub"), &alias).unwrap();

    let out = perform(move_op(&[&tree, &dst.join("other")], &alias)).await;

    let selection = out
        .result
        .as_ref()
        .err()
        .unwrap()
        .selection
        .clone()
        .unwrap();
    let other = (dst.join("other"), alias.join("other"));
    assert_eq!(selection.moved, [other]);
    let expected = fl!("step-rename", name = "tree", cause = "Invalid argument");
    assert_eq!(out.err(), expected);
    assert_eq!(
        snapshot(&src),
        BTreeMap::from([
            (PathBuf::from("tree"), Entry::Dir),
            (PathBuf::from("tree/f"), file("f", 0o644)),
            (PathBuf::from("tree/sub"), Entry::Dir),
            (PathBuf::from("tree/sub/other"), file("other", 0o644)),
        ])
    );
}

/// The system lets a folder be copied into itself. What it held before arrives there.
#[test(compio::test)]
async fn a_folder_copied_into_itself_through_a_link_gets_a_copy_of_what_it_held() {
    let (tmp, src, dst) = src_dst();
    let tree = src.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    write(&tree.join("f"), "f", 0o644);
    write(&tree.join("sub/g"), "g", 0o644);
    write(&dst.join("other"), "other", 0o644);
    let alias = tmp.path().join("alias");
    symlink(tree.join("sub"), &alias).unwrap();

    let op = copy_op(&[&tree, &dst.join("other")], &alias);
    perform(op).await.ok();

    let entry = |path: &str, content: Option<&str>| {
        let entry = content.map_or(Entry::Dir, |content| file(content, 0o644));
        (PathBuf::from(path), entry)
    };
    assert_eq!(
        snapshot(&src),
        BTreeMap::from([
            entry("tree", None),
            entry("tree/f", Some("f")),
            entry("tree/sub", None),
            entry("tree/sub/g", Some("g")),
            entry("tree/sub/other", Some("other")),
            entry("tree/sub/tree", None),
            entry("tree/sub/tree/f", Some("f")),
            entry("tree/sub/tree/sub", None),
            entry("tree/sub/tree/sub/g", Some("g")),
        ])
    );
}

/// The contents of the files below `root`, sorted.
#[cfg(target_os = "linux")]
fn contents(root: &Path) -> Vec<String> {
    let mut contents: Vec<_> = snapshot(root)
        .into_values()
        .filter_map(|entry| match entry {
            Entry::File { data, .. } => Some(String::from_utf8(data).unwrap()),
            _ => None,
        })
        .collect();
    contents.sort();
    contents
}

/// Names that differ only by case, selected themselves or in a folder, meet at a drive that
/// ignores case. `old` is there before and gets the first question, answered with "Apply to all".
#[cfg(target_os = "linux")]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored case_insensitive"]
#[test(compio::test)]
async fn names_that_meet_on_a_case_insensitive_drive_are_a_conflict_like_any_other() {
    use ReplaceResult::{KeepBoth, Replace, Skip};

    for (moving, in_folder, verify) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        for answer in [Replace(true), Skip(true), KeepBoth(true)] {
            let case = format!("moving {moving}, folder {in_folder}, verify {verify}, {answer:?}");
            let (_tmp, src, dst) = src_dst();
            let dst = case_insensitive_drive(&dst);
            let folder = if in_folder { "d" } else { "" };
            for (root, name, content) in [
                (&src, "a.txt", "one"),
                (&src, "A.txt", "two"),
                (&src, "old", "new"),
                (&dst, "old", "old"),
            ] {
                fs::create_dir_all(root.join(folder)).unwrap();
                write(&root.join(folder).join(name), content, 0o644);
            }
            let paths = if in_folder {
                vec![src.join("d")]
            } else {
                ["old", "a.txt", "A.txt"]
                    .map(|name| src.join(name))
                    .to_vec()
            };
            let to = dst.clone();
            let op = if moving {
                Operation::Move {
                    paths,
                    to,
                    cross_device_copy: false,
                    verify,
                }
            } else {
                Operation::Copy { paths, to, verify }
            };
            let out = perform_with(op, answer).await;

            let (requests, failed) = (out.replace_requests, out.result.is_err());
            let (left, arrived) = (contents(&src), contents(&dst));
            let status = std::process::Command::new("umount").arg(&dst).status();
            assert!(status.unwrap().success());
            for content in ["one", "two"] {
                assert!(
                    left.iter().chain(&arrived).any(|found| found == content),
                    "{content} is lost: {case}"
                );
            }
            // The order in a folder is up to the drive, and "old" can come last there
            match answer {
                Replace(_) if in_folder => assert!((1..=2).contains(&requests), "{case}"),
                Replace(_) => assert_eq!(requests, 2, "{case}"),
                _ => assert_eq!(requests, 1, "{case}"),
            }
            assert_eq!(
                arrived.len(),
                match answer {
                    KeepBoth(_) => 4,
                    _ => 2,
                },
                "{case}"
            );
            assert!(!failed, "{case}");
            if moving {
                let expected = match answer {
                    Replace(_) => 1,
                    Skip(_) => 2,
                    _ => 0,
                };
                assert_eq!(left.len(), expected, "{case}: {left:?}");
            } else {
                assert_eq!(left.len(), 3, "{case}");
            }
        }
    }
}

#[test(compio::test)]
async fn move_offers_replace_for_an_unrelated_dangling_destination() {
    for (answer, replaced) in [
        (ReplaceResult::Cancel, false),
        (ReplaceResult::Replace(false), true),
    ] {
        let (_tmp, src, dst) = src_dst();
        let from = src.join("item");
        let to = dst.join("item");
        write(&from, "original", 0o644);
        symlink("missing", &to).unwrap();

        let out = perform_with(move_op(&[&from], &dst), answer).await;

        assert_eq!(out.replace_requests, 1);
        if replaced {
            out.ok();
            assert!(!from.exists());
            assert_eq!(
                snapshot(&dst),
                BTreeMap::from([(PathBuf::from("item"), file("original", 0o644))])
            );
        } else {
            assert_eq!(out.err(), fl!("cancelled"));
            assert_eq!(fs::read_to_string(&from).unwrap(), "original");
            assert_eq!(fs::read_link(&to).unwrap(), Path::new("missing"));
        }
    }
}

#[test(compio::test)]
async fn copy_dangling_symlink_keeps_the_existing_destination() {
    let (_tmp, src, dst) = src_dst();
    let from = src.join("item");
    let to = dst.join("item");
    symlink("missing", &from).unwrap();
    write(&to, "original", 0o644);

    let out = perform_with(copy_op(&[&from], &dst), ReplaceResult::Replace(false)).await;
    assert_eq!(out.replace_requests, 0);
    assert!(out.err().contains("failed to read metadata"));
    assert_eq!(fs::read_link(&from).unwrap(), Path::new("missing"));
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([(PathBuf::from("item"), file("original", 0o644))])
    );
}

/// The skipped file stays with the folders that hold it, and nothing else is left behind.
#[test(compio::test)]
async fn a_file_skipped_in_a_folder_merge_stays_and_the_rest_is_moved() {
    let (_tmp, src, dst) = src_dst();
    for root in [&src, &dst] {
        fs::create_dir_all(root.join("d/sub")).unwrap();
        write(&root.join("d/sub/clash"), root.to_str().unwrap(), 0o644);
    }
    fs::create_dir_all(src.join("d/new/deep")).unwrap();
    for name in ["d/first", "d/sub/other", "d/new/deep/file", "d/zlast"] {
        write(&src.join(name), name, 0o644);
    }

    let out = perform_with(move_op(&[&src.join("d")], &dst), ReplaceResult::Skip(false)).await;

    assert_eq!(out.replace_requests, 1);
    assert_eq!(out.ok().skipped, Some(0));
    let entry = |path: &str, content: Option<&str>| {
        let entry = content.map_or(Entry::Dir, |content| file(content, 0o644));
        (PathBuf::from(path), entry)
    };
    assert_eq!(
        snapshot(&src),
        BTreeMap::from([
            entry("d", None),
            entry("d/sub", None),
            entry("d/sub/clash", src.to_str()),
        ])
    );
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            entry("d", None),
            entry("d/first", Some("d/first")),
            entry("d/new", None),
            entry("d/new/deep", None),
            entry("d/new/deep/file", Some("d/new/deep/file")),
            entry("d/sub", None),
            entry("d/sub/clash", dst.to_str()),
            entry("d/sub/other", Some("d/sub/other")),
            entry("d/zlast", Some("d/zlast")),
        ])
    );
}

/// The sources are removed in reverse order, so the skipped file in the last item comes first.
/// With `/dev/shm` on another device this also covers a move that copies.
#[test(compio::test)]
async fn a_skip_in_the_last_item_leaves_nothing_of_the_others_in_both_places() {
    let (_tmp, src, dst) = src_dst();
    let mut targets = vec![dst.clone()];
    let shm = tempfile::tempdir_in("/dev/shm").ok();
    targets.extend(shm.as_ref().map(|shm| shm.path().to_path_buf()));
    for dst in targets {
        for (path, content) in [
            (src.join("a/one"), "one"),
            (src.join("a/sub/two"), "two"),
            (src.join("b/clash"), "new"),
            (src.join("b/three"), "three"),
            (dst.join("a/old"), "old"),
            (dst.join("b/clash"), "old"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            write(&path, content, 0o644);
        }
        let op = move_op(&[&src.join("a"), &src.join("b")], &dst);

        let out = perform_with(op.clone(), ReplaceResult::Skip(false)).await;

        assert_eq!(out.replace_requests, 1);
        let selection = out.ok();
        assert_eq!(
            snapshot(&src),
            BTreeMap::from([
                (PathBuf::from("b"), Entry::Dir),
                (PathBuf::from("b/clash"), file("new", 0o644)),
            ])
        );
        assert_eq!(
            snapshot(&dst),
            BTreeMap::from([
                (PathBuf::from("a"), Entry::Dir),
                (PathBuf::from("a/old"), file("old", 0o644)),
                (PathBuf::from("a/one"), file("one", 0o644)),
                (PathBuf::from("a/sub"), Entry::Dir),
                (PathBuf::from("a/sub/two"), file("two", 0o644)),
                (PathBuf::from("b"), Entry::Dir),
                (PathBuf::from("b/clash"), file("old", 0o644)),
                (PathBuf::from("b/three"), file("three", 0o644)),
            ])
        );
        let text = op.completed_text(&selection);
        let plain = text.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(
            plain,
            format!(
                "Moved 2 items from \"src\" to \"{}\". Skipped items were kept in the source.",
                dst.file_name().unwrap().to_str().unwrap()
            )
        );
        assert_eq!(op.toast(&selection), Some(text));
        assert_eq!(op.toast(&OperationSelection::default()), None);
    }
}

/// An item of which nothing was moved is not counted as moved.
#[test(compio::test)]
async fn items_skipped_as_a_whole_are_not_counted_as_moved() {
    let (_tmp, src, dst) = src_dst();
    for root in [&src, &dst] {
        fs::create_dir(root.join("d")).unwrap();
        write(&root.join("d/clash"), "clash", 0o644);
        write(&root.join("f"), "f", 0o644);
    }
    write(&src.join("new"), "new", 0o644);
    let op = move_op(&[&src.join("d"), &src.join("f"), &src.join("new")], &dst);

    let out = perform_with(op.clone(), ReplaceResult::Skip(true)).await;

    let done = out.ok();
    assert_eq!(done.skipped, Some(2));
    assert!(!src.join("new").exists());
    let text = op.completed_text(&done);
    let plain = text.replace(['\u{2068}', '\u{2069}'], "");
    assert!(plain.starts_with("Moved 1 item from"), "{plain}");
}

/// A folder that something else keeps in place is still a failure, also beside a skipped file.
#[test(compio::test)]
async fn a_source_folder_that_cannot_be_removed_is_still_reported_after_a_skip() {
    let (_tmp, src, dst) = src_dst();
    for root in [&src, &dst] {
        fs::create_dir_all(root.join("d/locked/inner")).unwrap();
        write(&root.join("d/clash"), "clash", 0o644);
    }
    read_only!(&src.join("d/locked"));

    let out = perform_with(move_op(&[&src.join("d")], &dst), ReplaceResult::Skip(false)).await;

    let expected = fl!(
        "step-remove-folder",
        name = "d/locked/inner",
        cause = "Permission denied"
    );
    assert_eq!(out.err(), expected);
}

// ---------------------------------------------------------------------------------------------
// Same-named items, as search results from different folders
// ---------------------------------------------------------------------------------------------

/// `<tmp>/src/first/report.txt` and `<tmp>/src/second/report.txt` with different contents,
/// a same-named folder in each, and an empty `<tmp>/dst`.
fn same_named(src: &Path) -> [PathBuf; 4] {
    for folder in ["first", "second"] {
        fs::create_dir_all(src.join(folder).join("photos")).unwrap();
        write(&src.join(folder).join("report.txt"), folder, 0o644);
        write(&src.join(folder).join("photos/shot.png"), folder, 0o644);
    }
    [
        src.join("first/report.txt"),
        src.join("second/report.txt"),
        src.join("first/photos"),
        src.join("second/photos"),
    ]
}

fn numbered(name: &str, ext: Option<&str>) -> PathBuf {
    let copy = fl!("copy_noun");
    PathBuf::from(match ext {
        Some(ext) => format!("{name} ({copy} 1).{ext}"),
        None => format!("{name} ({copy} 1)"),
    })
}

/// Both report.txt files and both photos folders arrive: the later of each pair is numbered,
/// in the order of the selection, without asking to replace the earlier one.
fn assert_both_arrived(dst: &Path) {
    assert_eq!(
        snapshot(dst),
        BTreeMap::from([
            (PathBuf::from("report.txt"), file("first", 0o644)),
            (numbered("report", Some("txt")), file("second", 0o644)),
            (PathBuf::from("photos"), Entry::Dir),
            (PathBuf::from("photos/shot.png"), file("first", 0o644)),
            (numbered("photos", None), Entry::Dir),
            (
                numbered("photos", None).join("shot.png"),
                file("second", 0o644)
            ),
        ])
    );
}

#[test(compio::test)]
async fn copy_of_same_named_items_keeps_both_and_the_originals() {
    let (_tmp, src, dst) = src_dst();
    let items = same_named(&src);
    let before = snapshot(&src);
    let paths: Vec<&Path> = items.iter().map(PathBuf::as_path).collect();

    let out = perform(copy_op(&paths, &dst)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    assert_both_arrived(&dst);
    assert_eq!(snapshot(&src), before);
}

#[test(compio::test)]
async fn move_of_same_named_items_keeps_both() {
    let (_tmp, src, dst) = src_dst();
    let items = same_named(&src);
    let paths: Vec<&Path> = items.iter().map(PathBuf::as_path).collect();

    // Before, both report.txt files were renamed onto the same name: the second replaced the
    // first, which was lost without a question.
    let out = perform(move_op(&paths, &dst)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    assert_both_arrived(&dst);
    assert_eq!(
        snapshot(&src),
        BTreeMap::from([
            (PathBuf::from("first"), Entry::Dir),
            (PathBuf::from("second"), Entry::Dir),
        ])
    );
}

#[test(compio::test)]
async fn move_of_same_named_files_keeps_both_twenty_times() {
    for _ in 0..20 {
        let (_tmp, src, dst) = src_dst();
        let [x, y] = files_named_a(&src);

        let out = perform(move_op(&[&x, &y], &dst)).await;
        assert_eq!(out.replace_requests, 0);
        out.ok();
        assert!(!x.exists() && !y.exists());
        assert_eq!(
            snapshot(&dst),
            BTreeMap::from([
                (PathBuf::from("a"), file("from x", 0o644)),
                (numbered("a", None), file("from y", 0o644)),
            ])
        );
    }
}

fn files_named_a(src: &Path) -> [PathBuf; 2] {
    ["x", "y"].map(|parent| {
        let dir = src.join(parent);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("a");
        write(&path, &format!("from {parent}"), 0o644);
        path
    })
}

#[test(compio::test)]
async fn move_of_same_named_files_replace_all_keeps_both() {
    let (_tmp, src, dst) = src_dst();
    let [x, y] = files_named_a(&src);
    write(&dst.join("a"), "old", 0o644);

    let out = perform_with(move_op(&[&x, &y], &dst), ReplaceResult::Replace(true)).await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert!(!x.exists() && !y.exists());
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from("a"), file("from x", 0o644)),
            (numbered("a", None), file("from y", 0o644)),
        ])
    );
}

#[test(compio::test)]
async fn move_asks_before_replacing_a_distinct_unicode_name() {
    let (_tmp, src, dst) = src_dst();
    // Vithkuqi A is folded by newer Unicode tables. This filesystem keeps both names.
    let upper = "\u{10570}";
    let lower = "\u{10597}";
    let x = src.join(upper);
    let y = src.join(lower);
    write(&x, "from x", 0o644);
    write(&y, "from y", 0o644);
    write(&dst.join(lower), "old", 0o644);
    assert!(!dst.join(upper).exists());

    let out = perform_with(move_op(&[&x, &y], &dst), ReplaceResult::Skip(false)).await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert!(!x.exists() && y.exists());
    assert_eq!(fs::read(&y).unwrap(), b"from y");
    assert_eq!(fs::read(dst.join(upper)).unwrap(), b"from x");
    assert_eq!(fs::read(dst.join(lower)).unwrap(), b"old");
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 2);
}

#[test(compio::test)]
async fn replace_all_moves_the_selected_merge_target_before_overwriting_its_old_path() {
    for cancel_first in [false, true] {
        let (_tmp, src, dst) = src_dst();
        let folder = src.join("x/d");
        let pending = dst.join("d/a");
        let last = src.join("y/a");
        for (path, payload) in [
            (folder.join("a"), "incoming from folder"),
            (pending.clone(), "pending at merge target"),
            (last.clone(), "incoming from y"),
            (dst.join("a"), "old at destination"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            write(&path, payload, 0o644);
        }

        let mut selection = vec![folder.as_path(), pending.as_path(), last.as_path()];
        if cancel_first {
            let out = perform_with(move_op(&selection, &dst), ReplaceResult::Cancel).await;
            assert_eq!(out.replace_requests, 1);
            assert_eq!(out.err(), fl!("cancelled"));
            assert_eq!(fs::read(&pending).unwrap(), b"pending at merge target");
            assert_eq!(fs::read(folder.join("a")).unwrap(), b"incoming from folder");
            assert_eq!(fs::read(dst.join("a")).unwrap(), b"old at destination");
            assert!(!last.exists());
            selection.pop();
        }

        let out = perform_with(move_op(&selection, &dst), ReplaceResult::Replace(true)).await;
        assert_eq!(out.replace_requests, 1);
        out.ok();
        assert!(!folder.exists() && !last.exists());
        assert_eq!(fs::read(dst.join("a")).unwrap(), b"pending at merge target");
        assert_eq!(fs::read(&pending).unwrap(), b"incoming from folder");
        assert_eq!(
            fs::read(dst.join(numbered("a", None))).unwrap(),
            b"incoming from y"
        );
    }
}

#[test(compio::test)]
async fn skip_all_keeps_a_selected_merge_target_and_moves_independent_entries() {
    let (_tmp, src, dst) = src_dst();
    let folder = src.join("x/d");
    let pending = dst.join("d/a");
    let independent = src.join("z/e");
    fs::create_dir(dst.join("e")).unwrap();
    for (path, content) in [
        (folder.join("a"), "incoming at conflict"),
        (folder.join("fresh"), "incoming without conflict"),
        (pending.clone(), "selected merge target"),
        (dst.join("a"), "old"),
        (independent.join("new"), "independent"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write(&path, content, 0o644);
    }

    let out = perform_with(
        move_op(&[&folder, &pending, &independent], &dst),
        ReplaceResult::Skip(true),
    )
    .await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert_eq!(fs::read(&pending).unwrap(), b"selected merge target");
    assert_eq!(fs::read(dst.join("a")).unwrap(), b"old");
    assert_eq!(fs::read(folder.join("a")).unwrap(), b"incoming at conflict");
    assert_eq!(
        fs::read(dst.join("d/fresh")).unwrap(),
        b"incoming without conflict"
    );
    assert_eq!(fs::read(dst.join("e/new")).unwrap(), b"independent");
    assert!(!independent.exists() && !folder.join("fresh").exists());
}

#[test(compio::test)]
async fn skip_all_retains_a_selected_folder_with_a_skipped_child() {
    let (_tmp, src, dst) = src_dst();
    let folder = src.join("x/d");
    let pending = dst.join("d/a");
    let independent = src.join("z/e");
    fs::create_dir(dst.join("e")).unwrap();
    for (path, content) in [
        (folder.join("a/f"), "incoming at conflict"),
        (folder.join("a/fresh"), "incoming without conflict"),
        (pending.join("f"), "selected merge target"),
        (pending.join("moved"), "sibling of skipped file"),
        (dst.join("a/f"), "old"),
        (independent.join("new"), "independent"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write(&path, content, 0o644);
    }

    let out = perform_with(
        move_op(&[&folder, &pending, &independent], &dst),
        ReplaceResult::Skip(true),
    )
    .await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert_eq!(
        fs::read(pending.join("f")).unwrap(),
        b"selected merge target"
    );
    assert_eq!(fs::read(dst.join("a/f")).unwrap(), b"old");
    assert_eq!(
        fs::read(folder.join("a/f")).unwrap(),
        b"incoming at conflict"
    );
    assert_eq!(
        fs::read(pending.join("fresh")).unwrap(),
        b"incoming without conflict"
    );
    assert_eq!(
        fs::read(dst.join("a/moved")).unwrap(),
        b"sibling of skipped file"
    );
    assert_eq!(fs::read(dst.join("e/new")).unwrap(), b"independent");
    assert!(!pending.join("moved").exists());
    assert!(!folder.join("a/fresh").exists());
    assert!(!independent.exists());
}

#[test(compio::test)]
async fn move_of_same_named_folders_keeps_both_when_first_merges() {
    let (_tmp, src, dst) = src_dst();
    let [x, y] = ["x", "y"].map(|parent| {
        let dir = src.join(parent).join("d");
        fs::create_dir_all(&dir).unwrap();
        write(&dir.join("f"), &format!("from {parent}"), 0o644);
        dir
    });
    fs::create_dir(dst.join("d")).unwrap();
    write(&dst.join("d/f"), "old", 0o644);

    let out = perform_with(move_op(&[&x, &y], &dst), ReplaceResult::Replace(true)).await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert!(!x.exists() && !y.exists());
    assert_eq!(fs::read(dst.join("d/f")).unwrap(), b"from x");
    assert_eq!(
        fs::read(dst.join(numbered("d", None)).join("f")).unwrap(),
        b"from y"
    );
}

#[test(compio::test)]
async fn move_of_same_named_files_can_retry_after_a_lost_rename_reply() {
    use super::destination::fault::LostAck;

    let (_tmp, src, dst) = src_dst();
    let [x, y, ..] = same_named(&src);
    let fault = LostAck::at(Stage::Publish, &dst);
    let out = perform(move_op(&[&x, &y], &dst)).await;
    assert_eq!(out.replace_requests, 0);
    assert!(matches!(
        out.result,
        Err(OperationError {
            kind: OperationErrorType::Unconfirmed(_),
            ..
        })
    ));
    drop(fault);
    assert!(!x.exists());
    assert_eq!(fs::read(&y).unwrap(), b"second");
    assert_eq!(fs::read(dst.join("report.txt")).unwrap(), b"first");

    let out = perform_with(move_op(&[&y], &dst), ReplaceResult::KeepBoth(false)).await;
    assert_eq!(out.replace_requests, 1);
    out.ok();
    assert!(!y.exists());
    assert_eq!(fs::read(dst.join("report.txt")).unwrap(), b"first");
    assert_eq!(
        fs::read(dst.join(numbered("report", Some("txt")))).unwrap(),
        b"second"
    );
}

#[test(compio::test)]
async fn move_of_same_named_items_into_the_folder_of_one_keeps_it() {
    let (_tmp, src, _dst) = src_dst();
    let [first, second, ..] = same_named(&src);
    let folder = src.join("first");

    let out = perform(move_op(&[&first, &second], &folder)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    // The one already there stays; the other arrives beside it.
    assert_eq!(fs::read_to_string(&first).unwrap(), "first");
    assert_eq!(
        fs::read_to_string(folder.join(numbered("report", Some("txt")))).unwrap(),
        "second"
    );
    assert!(!second.exists());
}

#[test(compio::test)]
async fn move_of_same_named_items_keeps_the_one_in_place_when_it_comes_last() {
    let (_tmp, src, _dst) = src_dst();
    let [first, second, ..] = same_named(&src);
    let folder = src.join("first");

    let out = perform(move_op(&[&second, &first], &folder)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    // Not the order of the selection: the file already there keeps its name.
    assert_eq!(fs::read_to_string(&first).unwrap(), "first");
    assert_eq!(
        fs::read_to_string(folder.join(numbered("report", Some("txt")))).unwrap(),
        "second"
    );
    assert!(!second.exists());
}

#[test(compio::test)]
async fn keep_both_never_takes_the_name_of_a_later_same_named_item() {
    let (_tmp, src, dst) = src_dst();
    let [first, second, ..] = same_named(&src);
    write(&src.join("x.txt"), "new x", 0o644);
    write(&dst.join("report.txt"), "old", 0o644);
    write(&dst.join("x.txt"), "old x", 0o644);

    // Keep both for the first report.txt, then Replace for all for x.txt. The second
    // report.txt was given "report (copy 1).txt" before the copy started.
    let answers = [ReplaceResult::KeepBoth(false), ReplaceResult::Replace(true)];
    let out = perform_answering(
        copy_op(&[&first, &src.join("x.txt"), &second], &dst),
        Controller::default(),
        |n| answers[n],
    )
    .await;
    assert_eq!(out.replace_requests, 2);
    out.ok();

    // The kept file got a name of its own, which the later item did not replace.
    let copy = fl!("copy_noun");
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from("report.txt"), file("old", 0o644)),
            (
                PathBuf::from(format!("report ({copy} 2).txt")),
                file("first", 0o644)
            ),
            (numbered("report", Some("txt")), file("second", 0o644)),
            (PathBuf::from("x.txt"), file("new x", 0o644)),
        ])
    );
}

#[test(compio::test)]
async fn same_named_items_with_names_that_are_not_utf8_keep_both() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let (_tmp, src, dst) = src_dst();
    let name = OsStr::from_bytes(b"caf\xe9");
    let folders = ["first", "second"].map(|folder| {
        let item = src.join(folder).join(name);
        fs::create_dir_all(&item).unwrap();
        write(&item.join("inside.txt"), folder, 0o644);
        item
    });

    let out = perform(copy_op(&[&folders[0], &folders[1]], &dst)).await;
    assert_eq!(out.replace_requests, 0);
    out.ok();

    // The second arrives as its own numbered folder, not merged into the destination.
    let mut numbered = name.to_owned();
    numbered.push(format!(" ({} 1)", fl!("copy_noun")));
    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from(name), Entry::Dir),
            (Path::new(name).join("inside.txt"), file("first", 0o644)),
            (PathBuf::from(&numbered), Entry::Dir),
            (
                Path::new(&numbered).join("inside.txt"),
                file("second", 0o644)
            ),
        ])
    );
}

#[test(compio::test)]
async fn keep_both_shortens_a_name_as_long_as_the_drive_allows() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let copy = fl!("copy_noun");
    // Linux drives take 255 bytes. This many are left beside the number and `ext`
    let room = |ext: &str| 255 - format!(" ({copy} 1){ext}").len();
    let long_ext = format!(".{}", "x".repeat(245));
    let dotted = format!("Mr. {}", "a".repeat(251));
    // The name, what is kept of it before the number, and what follows the number
    let cases: [(Vec<u8>, Vec<u8>, &str); 7] = [
        (
            format!("{}.html", "a".repeat(250)).into(),
            "a".repeat(room(".html")).into(),
            ".html",
        ),
        // The cut falls between characters
        (
            format!("{}.html", "é".repeat(125)).into(),
            "é".repeat(room(".html") / 2).into(),
            ".html",
        ),
        (
            format!("{}.tar.gz", "€".repeat(82)).into(),
            "€".repeat(room(".tar.gz") / 3).into(),
            ".tar.gz",
        ),
        // A name in an older encoding is cut between bytes
        (
            [&[0xa3; 251][..], b".txt"].concat(),
            vec![0xa3; room(".txt")],
            ".txt",
        ),
        // The extension just fits beside the number
        (format!("nine char{long_ext}").into(), Vec::new(), &long_ext),
        // There is no stem to cut
        (".tar.gz".into(), Vec::new(), ".tar.gz"),
        // What follows the dot is most of the name, not an extension that could be kept
        (dotted.clone().into(), dotted[..room("")].into(), ""),
    ];
    for (name, kept, ext) in cases {
        let name = OsString::from_vec(name);
        let numbered = |n: u32| {
            let mut numbered = kept.clone();
            numbered.extend(format!(" ({copy} {n}){ext}").into_bytes());
            PathBuf::from(OsString::from_vec(numbered))
        };
        for op in [copy_op, move_op] {
            let (_tmp, src, dst) = src_dst();
            for dir in [&src, &dst] {
                let content = if *dir == src { "new" } else { "old" };
                write(&dir.join("0.txt"), content, 0o644);
                write(&dir.join(&name), content, 0o644);
            }

            // The answer for all is given at the first file
            perform_with(
                op(&[&src.join("0.txt"), &src.join(&name)], &dst),
                ReplaceResult::KeepBoth(true),
            )
            .await
            .ok();

            assert_eq!(
                snapshot(&dst),
                BTreeMap::from([
                    (PathBuf::from("0.txt"), file("old", 0o644)),
                    (self::numbered("0", Some("txt")), file("new", 0o644)),
                    (PathBuf::from(&name), file("old", 0o644)),
                    (numbered(1), file("new", 0o644)),
                ])
            );

            // Pasting into its own folder numbers it the same way, past the taken name
            perform(copy_op(&[&dst.join(&name)], &dst)).await.ok();
            assert_eq!(fs::read_to_string(dst.join(numbered(2))).unwrap(), "old");
        }
    }
}

#[test]
fn keep_both_offers_a_drive_that_counts_characters_the_whole_name_first() {
    let copy = fl!("copy_noun");
    // exFAT and NTFS store this, numbered, although it is well over 255 bytes
    let title = "あ".repeat(100);

    let first = super::unique_paths(Path::new(&format!("{title}.txt")), Path::new("usb"), false)
        .nth(1)
        .and_then(|mut spellings| spellings.next());

    assert_eq!(
        first,
        Some(PathBuf::from(format!("usb/{title} ({copy} 1).txt")))
    );
}

#[test(compio::test)]
async fn same_named_items_onto_a_taken_name_ask_only_for_the_first() {
    let (_tmp, src, dst) = src_dst();
    let [first, second, ..] = same_named(&src);
    write(&dst.join("report.txt"), "old", 0o644);

    let out = perform_with(
        copy_op(&[&first, &second], &dst),
        ReplaceResult::Skip(false),
    )
    .await;
    // The file already there is asked about; the second is numbered as before.
    assert_eq!(out.replace_requests, 1);
    out.ok();

    assert_eq!(
        snapshot(&dst),
        BTreeMap::from([
            (PathBuf::from("report.txt"), file("old", 0o644)),
            (numbered("report", Some("txt")), file("second", 0o644)),
        ])
    );
}

// ---------------------------------------------------------------------------------------------
// Delete (move to trash)
// ---------------------------------------------------------------------------------------------

/// Without gvfs there is no trash backend: deleting always fails and never touches the file.
#[cfg(not(feature = "gvfs"))]
#[test(compio::test)]
async fn delete_without_trash_backend_fails_and_keeps_files() {
    let tmp = tempdir().unwrap();
    write(&tmp.path().join("a.txt"), "alpha", 0o644);
    let before = snapshot(tmp.path());

    let msg = perform(Operation::Delete {
        paths: vec![tmp.path().join("a.txt")],
    })
    .await
    .err();

    assert_eq!(msg, "trashing files not supported on this platform");
    assert_eq!(snapshot(tmp.path()), before);

    let msg = perform(Operation::Delete {
        paths: vec![tmp.path().join("missing")],
    })
    .await
    .err();
    assert_eq!(msg, "trashing files not supported on this platform");
}

#[cfg(feature = "gvfs")]
mod trash {
    //! Deleting uses the real desktop trash, which must never be touched by tests. The scenario
    //! therefore runs in a child copy of this test binary whose `XDG_DATA_HOME` points into a
    //! private temporary directory (GIO reads it once, so it cannot be changed in-process).
    //! `HOME` points there too: GIO uses that trash only for files on the same device as the home
    //! folder, and the temporary directory may be a mount of its own.

    use test_log::test;

    use super::*;

    const ROOT_VAR: &str = "ASTROFARER_TEST_PRIVATE_TRASH_ROOT";

    #[test]
    fn delete_moves_items_to_a_private_trash() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("data")).unwrap();
        fs::create_dir(root.path().join("fixture")).unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--test-threads=1",
                "--nocapture",
                "private_trash_child_",
            ])
            .env(ROOT_VAR, root.path())
            .env("HOME", root.path())
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("TMPDIR", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child failed:\n{stdout}\n{stderr}"
        );

        // The trashed items ended up in the private trash only.
        let trash = root.path().join("data/Trash");
        let mut names: Vec<_> = fs::read_dir(trash.join("files"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["dir", "file.txt", "link", "ok-before-failure"]);
        assert_eq!(
            fs::read_to_string(trash.join("files/file.txt")).unwrap(),
            "alpha"
        );
        assert_eq!(
            fs::read_to_string(trash.join("files/dir/inner.txt")).unwrap(),
            "inner"
        );
        // A trashed symlink is moved as a link, not as its target.
        assert_eq!(
            fs::read_link(trash.join("files/link")).unwrap(),
            Path::new("file.txt")
        );
        let info = fs::read_to_string(trash.join("info/file.txt.trashinfo")).unwrap();
        assert!(
            info.contains(&format!(
                "Path={}",
                root.path().join("fixture/file.txt").display()
            )),
            "{info}"
        );
    }

    /// Only meaningful inside the child process started above; a no-op otherwise.
    #[test(compio::test)]
    #[ignore = "runs only in the child process that its parent test starts"]
    async fn private_trash_child_delete() {
        let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
            return;
        };
        // Refuse to run against anything but the private trash.
        assert_eq!(
            std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            Some(root.join("data"))
        );
        let fixture = root.join("fixture");

        write(&fixture.join("file.txt"), "alpha", 0o644);
        fs::create_dir(fixture.join("dir")).unwrap();
        write(&fixture.join("dir/inner.txt"), "inner", 0o644);
        symlink("file.txt", fixture.join("link")).unwrap();

        let controller = Controller::default();
        let sel = perform_controlled(
            Operation::Delete {
                paths: vec![
                    fixture.join("file.txt"),
                    fixture.join("dir"),
                    fixture.join("link"),
                ],
            },
            ReplaceResult::Cancel,
            controller.clone(),
        )
        .await
        .ok();
        // Trashing counts items; it cannot know the bytes
        let counts = controller.snapshot();
        assert_eq!((counts.files_done, counts.total_files), (3, Some(3)));
        assert_eq!((counts.bytes_done, counts.total_bytes), (0, None));
        assert_eq!(counts.current_path, Some(fixture.join("link")));

        assert!(snapshot(&fixture).is_empty());
        assert!(sel.ignored.is_empty() && sel.selected.is_empty());

        // Failure: a missing item stops the operation. Items before it stay trashed and items
        // after it are not attempted (there is no rollback).
        write(&fixture.join("ok-before-failure"), "1", 0o644);
        write(&fixture.join("untouched-after-failure"), "2", 0o644);
        let msg = perform(Operation::Delete {
            paths: vec![
                fixture.join("ok-before-failure"),
                fixture.join("missing"),
                fixture.join("untouched-after-failure"),
            ],
        })
        .await
        .err();
        assert!(!msg.is_empty());
        assert_eq!(
            snapshot(&fixture),
            BTreeMap::from([(PathBuf::from("untouched-after-failure"), file("2", 0o644))])
        );
    }

    #[test]
    fn a_name_that_is_not_utf8_is_listed_in_a_private_trash_and_restored() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("data")).unwrap();
        fs::create_dir(root.path().join("fixture")).unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--test-threads=1",
                "--nocapture",
                "private_trash_not_utf8_child",
            ])
            .env(ROOT_VAR, root.path())
            .env("HOME", root.path())
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("TMPDIR", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child failed:\n{stdout}\n{stderr}"
        );
    }

    /// Only meaningful inside the child process started above; a no-op otherwise.
    #[test(compio::test)]
    #[ignore = "runs only in the child process that its parent test starts"]
    async fn private_trash_not_utf8_child() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        use crate::config::IconSizes;
        use crate::item::ItemMetadata;

        let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
            return;
        };
        // Refuse to run against anything but the private trash.
        assert_eq!(
            std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            Some(root.join("data"))
        );
        let fixture = root.join("fixture");
        let names = [b"caf\xe9", b"caf\xe8"].map(|name| OsStr::from_bytes(name));
        for name in names {
            write(&fixture.join(name), &format!("{name:?}"), 0o644);
        }
        let before = snapshot(&fixture);

        perform(Operation::Delete {
            paths: names.map(|name| fixture.join(name)).to_vec(),
        })
        .await
        .ok();
        assert!(snapshot(&fixture).is_empty());

        let listed = crate::scan::scan_path(&root.join("data/Trash/files"), IconSizes::default());
        let shown: Vec<_> = listed.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(shown, ["caf\u{fffd}"; 2]);
        let items: Vec<_> = listed
            .into_iter()
            .map(|item| match item.metadata {
                ItemMetadata::Trash { entry, .. } => entry,
                other => panic!("not in the trash: {other:?}"),
            })
            .collect();
        let mut stored: Vec<_> = items.iter().map(|item| item.name.as_os_str()).collect();
        stored.sort();
        assert_eq!(stored, [names[1], names[0]]);

        perform(Operation::Restore {
            items,
            missing: Vec::new(),
        })
        .await
        .ok();
        assert_eq!(snapshot(&fixture), before);
    }

    #[test]
    fn delete_keeps_same_named_items_apart_in_a_private_trash() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("data")).unwrap();
        fs::create_dir(root.path().join("fixture")).unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--test-threads=1",
                "--nocapture",
                "private_trash_same_named_child",
            ])
            .env(ROOT_VAR, root.path())
            .env("HOME", root.path())
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("TMPDIR", root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child failed:\n{stdout}\n{stderr}"
        );

        // Each report.txt is in the private trash under a name of its own, with its contents,
        // and its record names the folder it came from, so each can be restored there.
        let trash = root.path().join("data/Trash");
        let mut trashed: Vec<(String, String)> = fs::read_dir(trash.join("files"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let info =
                    fs::read_to_string(trash.join(format!("info/{name}.trashinfo"))).unwrap();
                let from = info
                    .lines()
                    .find_map(|line| line.strip_prefix("Path="))
                    .unwrap()
                    .to_owned();
                (from, fs::read_to_string(entry.path()).unwrap())
            })
            .collect();
        trashed.sort();
        let fixture = root.path().join("fixture");
        assert_eq!(
            trashed,
            [
                (
                    fixture.join("first/report.txt").display().to_string(),
                    "first".to_owned()
                ),
                (
                    fixture.join("second/report.txt").display().to_string(),
                    "second".to_owned()
                ),
            ]
        );
    }

    /// Only meaningful inside the child process started above; a no-op otherwise.
    #[test(compio::test)]
    #[ignore = "runs only in the child process that its parent test starts"]
    async fn private_trash_same_named_child() {
        let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
            return;
        };
        // Refuse to run against anything but the private trash.
        assert_eq!(
            std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            Some(root.join("data"))
        );
        let fixture = root.join("fixture");
        for folder in ["first", "second"] {
            fs::create_dir(fixture.join(folder)).unwrap();
            write(&fixture.join(folder).join("report.txt"), folder, 0o644);
            write(&fixture.join(folder).join("notes.txt"), "notes", 0o644);
        }

        perform(Operation::Delete {
            paths: vec![
                fixture.join("first/report.txt"),
                fixture.join("second/report.txt"),
            ],
        })
        .await
        .ok();

        // Only the chosen files went; what is beside them stays.
        assert_eq!(
            snapshot(&fixture),
            BTreeMap::from([
                (PathBuf::from("first"), Entry::Dir),
                (PathBuf::from("first/notes.txt"), file("notes", 0o644)),
                (PathBuf::from("second"), Entry::Dir),
                (PathBuf::from("second/notes.txt"), file("notes", 0o644)),
            ])
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Rename
// ---------------------------------------------------------------------------------------------

#[test(compio::test)]
async fn rename_file_keeps_contents_and_mode() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("old.txt");
    let to = tmp.path().join("new.txt");
    write(&from, "alpha", 0o640);

    let sel = perform(rename_op(&from, &to)).await.ok();

    assert!(!from.exists());
    assert_eq!(fs::read_to_string(&to).unwrap(), "alpha");
    assert_eq!(mode(&to), 0o640);
    assert_eq!(sel.ignored, vec![from]);
    assert_eq!(sel.selected, vec![to]);
}

#[test(compio::test)]
async fn rename_directory_keeps_tree_and_symlinks() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("old");
    let to = tmp.path().join("new");
    fs::create_dir_all(from.join("sub")).unwrap();
    write(&from.join("sub/a.txt"), "a", 0o600);
    symlink("sub/a.txt", from.join("link")).unwrap();
    let before = snapshot(&from);

    perform(rename_op(&from, &to)).await.ok();

    assert!(!from.exists());
    assert_eq!(snapshot(&to), before);
    assert_eq!(before[Path::new("link")], link("sub/a.txt"));
}

#[test(compio::test)]
async fn rename_symlink_renames_the_link_not_its_target() {
    let tmp = tempdir().unwrap();
    write(&tmp.path().join("target"), "t", 0o644);
    symlink("target", tmp.path().join("old-link")).unwrap();

    perform(rename_op(
        &tmp.path().join("old-link"),
        &tmp.path().join("new-link"),
    ))
    .await
    .ok();

    assert!(fs::symlink_metadata(tmp.path().join("old-link")).is_err());
    assert_eq!(
        fs::read_link(tmp.path().join("new-link")).unwrap(),
        Path::new("target")
    );
    assert_eq!(fs::read_to_string(tmp.path().join("target")).unwrap(), "t");
}

#[test(compio::test)]
async fn rename_onto_existing_file_fails_and_keeps_both() {
    let tmp = tempdir().unwrap();
    let from = tmp.path().join("from.txt");
    let to = tmp.path().join("to.txt");
    write(&from, "new", 0o644);
    write(&to, "precious", 0o644);

    let msg = perform(rename_op(&from, &to)).await.err();

    assert!(msg.contains("File exists"), "{msg}");
    assert_eq!(fs::read_to_string(&from).unwrap(), "new");
    assert_eq!(fs::read_to_string(&to).unwrap(), "precious");
}

#[test(compio::test)]
async fn rename_onto_incompatible_or_non_empty_destination_fails() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("dir");
    let full = tmp.path().join("full");
    let file_path = tmp.path().join("file");
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(full.join("child")).unwrap();
    write(&file_path, "data", 0o644);
    let before = snapshot(tmp.path());

    for (from, to) in [(&file_path, &dir), (&dir, &full), (&dir, &file_path)] {
        let msg = perform(rename_op(from, to)).await.err();
        assert!(msg.contains("File exists"), "{msg}");
    }

    assert_eq!(snapshot(tmp.path()), before);
}

#[test(compio::test)]
async fn rename_missing_source_fails() {
    let tmp = tempdir().unwrap();
    write(&tmp.path().join("other"), "o", 0o644);
    let before = snapshot(tmp.path());

    let msg = perform(rename_op(
        &tmp.path().join("missing"),
        &tmp.path().join("new"),
    ))
    .await
    .err();

    assert!(msg.contains("No such file or directory"), "{msg}");
    assert_eq!(snapshot(tmp.path()), before);
}

#[test(compio::test)]
async fn rename_in_read_only_parent_fails() {
    let tmp = tempdir().unwrap();
    let parent = tmp.path().join("ro");
    fs::create_dir(&parent).unwrap();
    write(&parent.join("old.txt"), "alpha", 0o644);
    let before = snapshot(&parent);
    read_only!(&parent);

    let msg = perform(rename_op(&parent.join("old.txt"), &parent.join("new.txt")))
        .await
        .err();

    assert!(msg.contains("Permission denied"), "{msg}");
    assert_eq!(snapshot(&parent), before);
}

// ---------------------------------------------------------------------------------------------
// NewFile / NewFolder
// ---------------------------------------------------------------------------------------------

#[test(compio::test)]
async fn new_file_creates_empty_file_and_selects_it() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("new.txt");

    let sel = perform(Operation::NewFile { path: path.clone() })
        .await
        .ok();

    assert!(fs::metadata(&path).unwrap().is_file());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    assert!(sel.ignored.is_empty());
    assert_eq!(sel.selected, vec![path]);
}

#[test(compio::test)]
async fn new_file_over_existing_file_fails_and_keeps_its_contents() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("existing.txt");
    write(&path, "precious", 0o600);

    let msg = perform(Operation::NewFile { path: path.clone() })
        .await
        .err();

    assert!(msg.contains("File exists"), "{msg}");
    assert_eq!(fs::read(&path).unwrap(), b"precious");
}

#[test(compio::test)]
async fn a_paused_move_to_trash_lets_another_operation_run() {
    let tmp = tempdir().unwrap();
    let created = tmp.path().join("new.txt");
    let paused = Controller::default();
    paused.pause();
    let to_trash = Operation::Delete {
        paths: vec![tmp.path().join("missing")],
    };

    let trashing = perform_controlled(to_trash, ReplaceResult::Cancel, paused.clone());
    let creating = async {
        let created = perform(Operation::NewFile {
            path: created.clone(),
        })
        .await;
        paused.cancel();
        created
    };
    let (trashed, created_file) = future::join(trashing, creating).await;

    created_file.ok();
    assert!(created.is_file());
    assert!(trashed.result.is_err());
}

#[test(compio::test)]
async fn new_file_on_existing_directory_fails() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("dir");
    fs::create_dir(&path).unwrap();

    let msg = perform(Operation::NewFile { path: path.clone() })
        .await
        .err();

    assert!(msg.contains("File exists"), "{msg}");
    assert!(path.is_dir());
}

#[test(compio::test)]
async fn new_file_with_missing_parent_fails() {
    let tmp = tempdir().unwrap();

    let msg = perform(Operation::NewFile {
        path: tmp.path().join("missing/new.txt"),
    })
    .await
    .err();

    assert!(msg.contains("No such file or directory"), "{msg}");
    assert!(snapshot(tmp.path()).is_empty());
}

#[test(compio::test)]
async fn new_file_in_read_only_parent_fails() {
    let tmp = tempdir().unwrap();
    read_only!(tmp.path());

    let msg = perform(Operation::NewFile {
        path: tmp.path().join("new.txt"),
    })
    .await
    .err();

    assert!(msg.contains("Permission denied"), "{msg}");
    assert!(snapshot(tmp.path()).is_empty());
}

#[test(compio::test)]
async fn new_folder_creates_empty_directory_and_selects_it() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("new-folder");

    let sel = perform(Operation::NewFolder { path: path.clone() })
        .await
        .ok();

    assert!(path.is_dir());
    assert!(fs::read_dir(&path).unwrap().next().is_none());
    assert!(sel.ignored.is_empty());
    assert_eq!(sel.selected, vec![path]);
}

#[test(compio::test)]
async fn new_folder_over_existing_path_fails_and_keeps_it() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("dir");
    let file_path = tmp.path().join("file");
    fs::create_dir(&dir).unwrap();
    write(&dir.join("inside"), "i", 0o644);
    write(&file_path, "data", 0o644);
    let before = snapshot(tmp.path());

    let msg = perform(Operation::NewFolder { path: dir }).await.err();
    assert!(msg.contains("File exists"), "{msg}");
    let msg = perform(Operation::NewFolder { path: file_path })
        .await
        .err();
    assert!(msg.contains("File exists"), "{msg}");

    assert_eq!(snapshot(tmp.path()), before);
}

#[test(compio::test)]
async fn new_folder_with_missing_parent_fails_without_creating_parents() {
    let tmp = tempdir().unwrap();

    let msg = perform(Operation::NewFolder {
        path: tmp.path().join("missing/child"),
    })
    .await
    .err();

    assert!(msg.contains("No such file or directory"), "{msg}");
    assert!(snapshot(tmp.path()).is_empty());
}

#[test(compio::test)]
async fn new_folder_in_read_only_parent_fails() {
    let tmp = tempdir().unwrap();
    read_only!(tmp.path());

    let msg = perform(Operation::NewFolder {
        path: tmp.path().join("new-folder"),
    })
    .await
    .err();

    assert!(msg.contains("Permission denied"), "{msg}");
    assert!(snapshot(tmp.path()).is_empty());
}

// ---------------------------------------------------------------------------------------------
// NewFromTemplate
// ---------------------------------------------------------------------------------------------

/// A Templates folder and an empty folder to create in, both inside `tmp`.
fn template_dirs(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let templates = tmp.path().join("Templates");
    let to = tmp.path().join("to");
    fs::create_dir(&templates).unwrap();
    fs::create_dir(&to).unwrap();
    (templates, to)
}

fn from_template(template: &Path, to: &Path) -> Operation {
    Operation::NewFromTemplate {
        template: template.to_path_buf(),
        to: to.to_path_buf(),
    }
}

#[test(compio::test)]
async fn new_from_template_copies_contents_without_running_it() {
    let tmp = tempdir().unwrap();
    let (templates, to) = template_dirs(&tmp);
    let ran = tmp.path().join("ran");
    let script = format!("#!/bin/sh\ntouch '{}'\n", ran.display());
    let template = templates.join("Script.sh");
    write(&template, &script, 0o755);
    let before = snapshot(&templates);

    let sel = perform(from_template(&template, &to)).await.ok();

    let created = to.join("Script.sh");
    assert_eq!(sel.selected, vec![created.clone()]);
    assert!(sel.ignored.is_empty());
    // Same contents, but the permissions of any new file: nothing becomes executable
    let umask_mode = {
        let probe = tmp.path().join("probe");
        fs::File::create(&probe).unwrap();
        mode(&probe)
    };
    assert_eq!(
        snapshot(&to),
        BTreeMap::from([("Script.sh".into(), file(&script, umask_mode))])
    );
    assert_eq!(mode(&created) & 0o111, 0);
    assert!(!ran.exists(), "the template was run");
    assert_eq!(snapshot(&templates), before);
}

#[test(compio::test)]
async fn new_from_template_numbers_a_taken_name_and_replaces_nothing() {
    let tmp = tempdir().unwrap();
    let (templates, to) = template_dirs(&tmp);
    let template = templates.join("Notes.txt");
    write(&template, "template", 0o644);
    let copy = |n: u32| to.join(format!("Notes ({} {n}).txt", fl!("copy_noun")));
    write(&to.join("Notes.txt"), "precious", 0o600);
    // A dangling link: writing through it would create a file outside
    let outside = tmp.path().join("outside.txt");
    symlink(&outside, copy(1)).unwrap();
    fs::create_dir(copy(2)).unwrap();
    let before = snapshot(tmp.path());

    for n in [3, 4] {
        let sel = perform(from_template(&template, &to)).await.ok();
        assert_eq!(sel.selected, vec![copy(n)]);
        assert_eq!(fs::read(copy(n)).unwrap(), b"template");
    }

    let mut after = snapshot(tmp.path());
    for n in [3, 4] {
        after.remove(copy(n).strip_prefix(tmp.path()).unwrap());
    }
    assert_eq!(after, before);
    assert!(!outside.exists());
}

#[test(compio::test)]
async fn new_from_template_refuses_what_is_not_a_regular_file() {
    let tmp = tempdir().unwrap();
    let (templates, to) = template_dirs(&tmp);
    // Opening a FIFO to read would wait for a writer
    let fifo = templates.join("Pipe");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let folder = templates.join("Folder");
    fs::create_dir(&folder).unwrap();

    let msg = perform(from_template(&fifo, &to)).await.err();
    assert!(msg.contains("not a regular file"), "{msg}");
    let msg = perform(from_template(&folder, &to)).await.err();
    assert!(msg.contains("not a regular file"), "{msg}");
    let msg = perform(from_template(&templates.join("missing"), &to))
        .await
        .err();
    assert!(msg.contains("No such file or directory"), "{msg}");

    // Not compared by `snapshot`, which would wait reading the FIFO
    assert!(snapshot(&to).is_empty());
    assert!(std::os::unix::fs::FileTypeExt::is_fifo(
        &fs::symlink_metadata(&fifo).unwrap().file_type()
    ));
    assert!(fs::read_dir(&folder).unwrap().next().is_none());
}

#[test(compio::test)]
async fn new_from_template_in_read_only_folder_fails() {
    let tmp = tempdir().unwrap();
    let (templates, to) = template_dirs(&tmp);
    let template = templates.join("Notes.txt");
    write(&template, "template", 0o644);
    read_only!(&to);

    let msg = perform(from_template(&template, &to)).await.err();

    assert!(msg.contains("Permission denied"), "{msg}");
    assert!(snapshot(&to).is_empty());
}

#[test(compio::test)]
async fn new_from_template_cancelled_leaves_no_partial_file() {
    let tmp = tempdir().unwrap();
    let (templates, to) = template_dirs(&tmp);
    let template = templates.join("Large.bin");
    fs::write(&template, vec![7u8; 1024 * 1024]).unwrap();
    let before = snapshot(&templates);
    let created = to.join("Large.bin");

    cancel_when(
        tmp.path(),
        from_template(&template, &to),
        {
            let created = created.clone();
            move || created.exists()
        },
        "copying the template",
    )
    .await;

    assert!(snapshot(&to).is_empty(), "{:?}", snapshot(&to));
    assert_eq!(snapshot(&templates), before);
}

// ---------------------------------------------------------------------------------------------
// SetPermissions
// ---------------------------------------------------------------------------------------------

#[test(compio::test)]
async fn set_permissions_changes_file_mode_only() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("a.txt");
    write(&path, "alpha", 0o644);

    let sel = perform(Operation::SetPermissions {
        path: path.clone(),
        mode: 0o600,
    })
    .await
    .ok();

    assert_eq!(mode(&path), 0o600);
    assert_eq!(fs::read_to_string(&path).unwrap(), "alpha");
    assert!(sel.ignored.is_empty());
    assert_eq!(sel.selected, vec![path.clone()]);

    perform(Operation::SetPermissions {
        path: path.clone(),
        mode: 0o755,
    })
    .await
    .ok();
    assert_eq!(mode(&path), 0o755);
}

#[test(compio::test)]
async fn set_permissions_changes_directory_mode_without_recursing() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("dir");
    fs::create_dir(&dir).unwrap();
    write(&dir.join("inner"), "i", 0o644);

    perform(Operation::SetPermissions {
        path: dir.clone(),
        mode: 0o750,
    })
    .await
    .ok();

    assert_eq!(mode(&dir), 0o750);
    assert_eq!(mode(&dir.join("inner")), 0o644);
}

#[test(compio::test)]
async fn set_permissions_through_symlink_changes_the_target() {
    let tmp = tempdir().unwrap();
    write(&tmp.path().join("target"), "t", 0o644);
    symlink("target", tmp.path().join("link")).unwrap();
    let link_mode = mode(&tmp.path().join("link"));

    perform(Operation::SetPermissions {
        path: tmp.path().join("link"),
        mode: 0o600,
    })
    .await
    .ok();

    assert_eq!(mode(&tmp.path().join("target")), 0o600);
    assert_eq!(mode(&tmp.path().join("link")), link_mode);
    assert_eq!(
        fs::read_link(tmp.path().join("link")).unwrap(),
        Path::new("target")
    );
}

#[test(compio::test)]
async fn set_permissions_can_remove_all_access_from_a_file() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("a.txt");
    write(&path, "alpha", 0o644);

    // There is no guard against locking oneself out: mode 0 is applied as is.
    perform(Operation::SetPermissions {
        path: path.clone(),
        mode: 0,
    })
    .await
    .ok();

    assert_eq!(mode(&path), 0);
}

#[test(compio::test)]
async fn set_permissions_on_missing_path_fails() {
    let tmp = tempdir().unwrap();
    symlink("missing-target", tmp.path().join("dangling")).unwrap();

    let msg = perform(Operation::SetPermissions {
        path: tmp.path().join("missing"),
        mode: 0o600,
    })
    .await
    .err();
    assert!(msg.contains("No such file or directory"), "{msg}");

    // A dangling symlink fails the same way, because the target is what gets changed.
    let msg = perform(Operation::SetPermissions {
        path: tmp.path().join("dangling"),
        mode: 0o600,
    })
    .await
    .err();
    assert!(msg.contains("No such file or directory"), "{msg}");
}

// ---------------------------------------------------------------------------------------------
// Compress / Extract
// ---------------------------------------------------------------------------------------------

fn compress_op(paths: &[&Path], to: &Path, archive_type: ArchiveType) -> Operation {
    Operation::Compress {
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        to: to.to_path_buf(),
        archive_type,
        level: CompressionLevel::default(),
        threads: CompressionThreads::default(),
        password: None,
    }
}

fn extract_op(archive: &Path, to: &Path, password: Option<&str>) -> Operation {
    Operation::Extract {
        paths: Box::new([archive.to_path_buf()]),
        to: to.to_path_buf(),
        password: password.map(|text| Password(text.to_owned())),
        progress: Default::default(),
    }
}

/// `<tmp>/proj` with files, an executable, nested and empty directories.
fn project_tree(tmp: &Path) -> PathBuf {
    let proj = tmp.join("proj");
    fs::create_dir_all(proj.join("sub/empty")).unwrap();
    write(&proj.join("readme.txt"), "hello", 0o644);
    write(&proj.join("sub/run.sh"), "#!/bin/sh\n", 0o755);
    write(&proj.join("sub/data.bin"), "\0\u{1}\u{2}", 0o600);
    proj
}

async fn round_trip(archive_type: ArchiveType) {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let before = snapshot(&proj);
    let archive = tmp.path().join(format!("proj{}", archive_type.extension()));

    let sel = perform(compress_op(&[&proj], &archive, archive_type))
        .await
        .ok();
    assert!(fs::metadata(&archive).unwrap().len() > 0);
    assert_eq!(sel.ignored, vec![proj.clone()]);
    assert_eq!(sel.selected, vec![archive.clone()]);
    assert_eq!(
        snapshot(&proj),
        before,
        "compressing leaves the source alone"
    );

    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let sel = perform(extract_op(&archive, &out, None)).await.ok();

    // The archive name (without its extension) becomes a new directory that holds `proj/`.
    let extracted = out.join("proj");
    assert_eq!(sel.ignored, vec![archive]);
    assert_eq!(sel.selected, vec![extracted.clone()]);
    assert_eq!(snapshot(&extracted.join("proj")), before);
    assert_eq!(snapshot(&extracted).len(), before.len() + 1);
}

#[test(compio::test)]
async fn compress_then_extract_zip_round_trips() {
    round_trip(ArchiveType::Zip).await;
}

#[test(compio::test)]
async fn compress_then_extract_tgz_round_trips() {
    round_trip(ArchiveType::Tgz).await;
}

#[test(compio::test)]
async fn compress_then_extract_tar_zst_round_trips() {
    round_trip(ArchiveType::TarZst).await;
}

/// Text that Deflate levels 1 and 9 compress differently.
fn compressible_text() -> String {
    (0..2000)
        .map(|i| format!("line {i} {}\n", i * i % 97))
        .collect()
}

/// `content` deflated at `level` by the encoder the ZIP writer uses.
fn deflate(content: &[u8], level: CompressionLevel) -> Vec<u8> {
    use std::io::Write;
    let level = flate2::Compression::new(level.deflate_level());
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), level);
    encoder.write_all(content).unwrap();
    encoder.finish().unwrap()
}

/// The level the archive was written at. A ZIP entry holds the text file deflated exactly as the
/// encoder does at that level; it is read in one piece, so the bytes cannot depend on how it was
/// fed. A gzip header records whether the fastest or the best level wrote it.
fn assert_written_at(archive: &Path, archive_type: ArchiveType, level: CompressionLevel) {
    use std::io::Read;
    match archive_type {
        ArchiveType::Zip => {
            let mut zip = zip::ZipArchive::new(fs::File::open(archive).unwrap()).unwrap();
            let index = zip.index_for_name("proj/text.txt").unwrap();
            let mut entry = zip.by_index_raw(index).unwrap();
            assert_eq!(entry.compression(), zip::CompressionMethod::Deflated);
            let mut raw = Vec::new();
            entry.read_to_end(&mut raw).unwrap();
            let expected = deflate(compressible_text().as_bytes(), level);
            assert_eq!(raw, expected, "{level:?}");
        }
        ArchiveType::Tgz => {
            let flag = match level {
                CompressionLevel::Fast => 4,
                CompressionLevel::Normal => 0,
                CompressionLevel::High => 2,
            };
            assert_eq!(fs::read(archive).unwrap()[8], flag, "{level:?}");
        }
        ArchiveType::TarZst => unreachable!(),
    }
}

#[test(compio::test)]
async fn compression_levels_write_readable_archives_at_that_level() {
    for &archive_type in ArchiveType::all() {
        if !archive_type.has_levels() {
            continue;
        }
        let mut sizes = Vec::new();
        for level in [CompressionLevel::Fast, CompressionLevel::High] {
            let tmp = tempdir().unwrap();
            let proj = project_tree(tmp.path());
            write(&proj.join("text.txt"), &compressible_text(), 0o644);
            let before = snapshot(&proj);
            let archive = tmp.path().join(format!("proj{}", archive_type.extension()));

            perform(Operation::Compress {
                paths: vec![proj.clone()],
                to: archive.clone(),
                archive_type,
                level,
                threads: CompressionThreads::default(),
                password: None,
            })
            .await
            .ok();
            assert_written_at(&archive, archive_type, level);
            sizes.push(fs::metadata(&archive).unwrap().len());

            let out = tmp.path().join("out");
            fs::create_dir(&out).unwrap();
            perform(extract_op(&archive, &out, None)).await.ok();
            let extracted = out.join("proj/proj");
            assert_eq!(snapshot(&extracted), before, "{archive_type:?} {level:?}");
        }
        assert!(sizes[1] < sizes[0], "{archive_type:?}: high {sizes:?}");
    }
}

/// The archive that `Compress` writes passes Test Archive, and the same stream cut short does not.
#[test(compio::test)]
async fn tar_zst_made_by_compress_passes_and_a_truncated_one_fails_the_test() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let archive = tmp.path().join("proj.tar.zst");
    perform(compress_op(&[&proj], &archive, ArchiveType::TarZst))
        .await
        .ok();
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(bytes[..4], [0x28, 0xb5, 0x2f, 0xfd], "a zstd frame");

    let verify = |path: &Path| Operation::Verify {
        path: path.to_path_buf(),
        password: None,
    };
    perform(verify(&archive)).await.ok();

    let cut = tmp.path().join("cut.tar.zst");
    for len in [0, 4, bytes.len() / 2, bytes.len() - 1] {
        fs::write(&cut, &bytes[..len]).unwrap();
        let out = perform(verify(&cut)).await;
        let message = out.err();
        assert!(message.contains("is damaged or is not"), "{len}: {message}");
    }
}

/// Contents of `project_tree`: "hello", a script and three bytes of data.
const PROJECT_BYTES: u64 = 5 + 10 + 3;
/// The project folder, its two sub folders and its three files.
const PROJECT_ENTRIES: u64 = 6;

async fn perform_counting(op: Operation) -> astrofarer_core::progress::ProgressSnapshot {
    let controller = Controller::default();
    perform_controlled(op, ReplaceResult::Cancel, controller.clone())
        .await
        .ok();
    controller.snapshot()
}

#[test(compio::test)]
async fn compress_reports_entries_and_content_bytes() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let proj = project_tree(tmp.path());
        let archive = tmp.path().join(format!("proj{}", archive_type.extension()));

        let seen = perform_counting(compress_op(&[&proj], &archive, *archive_type)).await;

        assert_eq!(seen.total_files, Some(PROJECT_ENTRIES), "{archive_type:?}");
        assert_eq!(seen.files_done, PROJECT_ENTRIES);
        assert_eq!(seen.total_bytes, Some(PROJECT_BYTES));
        assert_eq!(seen.bytes_done, PROJECT_BYTES);
        assert!(seen.current_path.is_some());
    }
}

#[test(compio::test)]
async fn extract_zip_reports_entries_and_declared_bytes() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let archive = tmp.path().join("proj.zip");
    perform(compress_op(&[&proj], &archive, ArchiveType::Zip))
        .await
        .ok();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();

    let seen = perform_counting(extract_op(&archive, &out, None)).await;

    assert_eq!(seen.total_files, Some(PROJECT_ENTRIES));
    assert_eq!(seen.files_done, PROJECT_ENTRIES);
    assert_eq!(seen.total_bytes, Some(PROJECT_BYTES));
    assert_eq!(seen.bytes_done, PROJECT_BYTES);
    assert!(seen.current_path.is_some());
}

#[test(compio::test)]
async fn extract_tar_reports_archive_bytes_and_no_file_count() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let archive = tmp.path().join("proj.tgz");
    perform(compress_op(&[&proj], &archive, ArchiveType::Tgz))
        .await
        .ok();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();

    let seen = perform_counting(extract_op(&archive, &out, None)).await;

    // A compressed tar says neither how many files nor how many bytes it unpacks to
    assert_eq!(seen.total_files, None);
    assert_eq!(seen.files_done, 0);
    let archive_len = fs::metadata(&archive).unwrap().len();
    assert_eq!(seen.total_bytes, Some(archive_len));
    assert_eq!(seen.bytes_done, archive_len);
}

#[test(compio::test)]
async fn permanent_delete_reports_files_and_no_bytes() {
    let tmp = tempdir().unwrap();
    let names = ["a", "b", "c"].map(|name| tmp.path().join(name));
    for name in &names {
        write(name, "some data", 0o644);
    }
    // Permanent deletion runs on tokio's blocking pool
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let controller = Controller::default();
    let sampler = controller.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_by_thread = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                seen.push(sampler.snapshot());
                std::thread::yield_now();
            }
            seen
        })
    };

    perform_controlled(
        Operation::PermanentlyDelete {
            paths: names.to_vec().into(),
        },
        ReplaceResult::Cancel,
        controller.clone(),
    )
    .await
    .ok();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let seen = seen_by_thread.join().unwrap();

    for name in &names {
        assert!(!name.exists(), "{} was not deleted", name.display());
    }
    let end = controller.snapshot();
    assert_eq!((end.files_done, end.total_files), (3, Some(3)));
    assert_eq!((end.bytes_done, end.total_bytes), (0, None));
    assert_eq!(end.current_path.as_deref(), Some(names[2].as_path()));
    let mut last = 0;
    for snapshot in seen {
        assert_eq!(snapshot.total_bytes, None);
        assert_eq!(snapshot.bytes_done, 0);
        assert!(snapshot.files_done >= last);
        assert!(snapshot.total_files.is_none_or(|total| total == 3));
        last = snapshot.files_done;
    }
}

#[test(compio::test)]
async fn operations_without_items_report_no_counts() {
    let tmp = tempdir().unwrap();
    let seen = perform_counting(Operation::NewFile {
        path: tmp.path().join("new"),
    })
    .await;
    assert_eq!(seen, Default::default());
}

// ---------------------------------------------------------------------------------------------
// Copy and move: progress counts of the whole operation
// ---------------------------------------------------------------------------------------------

fn copy_op(paths: &[&Path], to: &Path) -> Operation {
    Operation::Copy {
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        to: to.to_path_buf(),
        verify: false,
    }
}

/// `<root>/mixed`: one large file among many small ones in nested folders. Returns the folder,
/// the number of files and the sum of their sizes.
fn mixed_folder(root: &Path) -> (PathBuf, u64, u64) {
    const LARGE: usize = 3 * 1024 * 1024 + 4321;
    let dir = root.join("mixed");
    fs::create_dir_all(dir.join("a/b")).unwrap();
    fs::write(dir.join("large.bin"), vec![9u8; LARGE]).unwrap();
    let (mut files, mut bytes) = (1, LARGE as u64);
    for n in 0..30 {
        let sub = ["", "a", "a/b"][n % 3];
        let len = 1 + n * 7;
        fs::write(dir.join(sub).join(format!("{n}.txt")), vec![b's'; len]).unwrap();
        files += 1;
        bytes += len as u64;
    }
    (dir, files, bytes)
}

async fn perform_counted(
    op: Operation,
) -> (
    astrofarer_core::progress::ProgressSnapshot,
    f32,
    OperationSelection,
) {
    let controller = Controller::default();
    let sel = perform_controlled(op, ReplaceResult::Cancel, controller.clone())
        .await
        .ok();
    (controller.snapshot(), controller.progress(), sel)
}

#[test(compio::test)]
async fn renamed_file_is_reported_as_one_item_without_bytes() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("a.txt"), "alpha", 0o640);

    let (seen, fraction, _) = perform_counted(move_op(&[&src.join("a.txt")], &dst)).await;

    assert!(dst.join("a.txt").exists());
    assert_eq!((seen.files_done, seen.total_files), (1, Some(1)));
    assert_eq!((seen.bytes_done, seen.total_bytes), (0, None));
    assert_eq!(seen.current_path, Some(src.join("a.txt")));
    assert_eq!(fraction, 1.0);
}

#[test(compio::test)]
async fn renamed_folder_is_reported_as_one_item_without_bytes() {
    let (_tmp, src, dst) = src_dst();
    let (mixed, _, _) = mixed_folder(&src);

    let (seen, fraction, _) = perform_counted(move_op(&[&mixed], &dst)).await;

    assert!(!mixed.exists());
    assert!(dst.join("mixed/large.bin").exists());
    assert_eq!((seen.files_done, seen.total_files), (1, Some(1)));
    assert_eq!((seen.bytes_done, seen.total_bytes), (0, None));
    assert_eq!(seen.current_path, Some(mixed));
    assert_eq!(fraction, 1.0);
}

#[test(compio::test)]
async fn merging_move_reports_every_file_and_byte() {
    let (_tmp, src, dst) = src_dst();
    let (mixed, files, bytes) = mixed_folder(&src);
    fs::create_dir(dst.join("mixed")).unwrap();
    write(&dst.join("mixed/existing.txt"), "kept", 0o644);

    let (seen, fraction, _) = perform_counted(move_op(&[&mixed], &dst)).await;

    assert!(!mixed.exists());
    assert_eq!((seen.files_done, seen.total_files), (files, Some(files)));
    assert_eq!((seen.bytes_done, seen.total_bytes), (bytes, Some(bytes)));
    assert_eq!(fraction, 1.0);
}

#[test(compio::test)]
async fn move_of_renamed_and_merged_items_counts_both() {
    let (_tmp, src, dst) = src_dst();
    write(&src.join("renamed.txt"), "alpha", 0o644);
    let (mixed, files, _) = mixed_folder(&src);
    fs::create_dir(dst.join("mixed")).unwrap();

    let (seen, fraction, _) =
        perform_counted(move_op(&[&src.join("renamed.txt"), &mixed], &dst)).await;

    assert!(dst.join("renamed.txt").exists() && !mixed.exists());
    // The renamed item is one file of the operation, whose bytes are then unknown
    assert_eq!(
        (seen.files_done, seen.total_files),
        (files + 1, Some(files + 1))
    );
    assert_eq!((seen.bytes_done, seen.total_bytes), (0, None));
    assert_eq!(fraction, 1.0);
}

#[test(compio::test)]
async fn copy_of_a_mixed_folder_reports_every_file_and_byte() {
    let (_tmp, src, dst) = src_dst();
    let (mixed, files, bytes) = mixed_folder(&src);

    let (seen, fraction, _) = perform_counted(copy_op(&[&mixed], &dst)).await;

    assert!(mixed.exists() && dst.join("mixed/large.bin").exists());
    assert_eq!((seen.files_done, seen.total_files), (files, Some(files)));
    assert_eq!((seen.bytes_done, seen.total_bytes), (bytes, Some(bytes)));
    assert!(seen.current_path.is_some());
    assert_eq!(fraction, 1.0);
}

#[test(compio::test)]
async fn compress_several_top_level_items_into_one_archive() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        write(&tmp.path().join("one.txt"), "1", 0o644);
        write(&tmp.path().join("two.txt"), "2", 0o644);
        let archive = tmp.path().join(format!("both{}", archive_type.extension()));

        perform(compress_op(
            &[&tmp.path().join("one.txt"), &tmp.path().join("two.txt")],
            &archive,
            *archive_type,
        ))
        .await
        .ok();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        perform(extract_op(&archive, &out, None)).await.ok();

        assert_eq!(
            snapshot(&out.join("both")),
            BTreeMap::from([
                (PathBuf::from("one.txt"), file("1", 0o644)),
                (PathBuf::from("two.txt"), file("2", 0o644)),
            ]),
            "{archive_type:?}"
        );
    }
}

#[test(compio::test)]
async fn compress_stores_symlinks_as_copies_of_their_targets() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let proj = tmp.path().join("proj");
        fs::create_dir(&proj).unwrap();
        write(&proj.join("real.txt"), "real", 0o644);
        symlink("real.txt", proj.join("link")).unwrap();
        let archive = tmp.path().join(format!("proj{}", archive_type.extension()));

        perform(compress_op(&[&proj], &archive, *archive_type))
            .await
            .ok();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        perform(extract_op(&archive, &out, None)).await.ok();

        // KNOWN DEFECT: symlinks are followed when archiving, so `link` comes back as a regular
        // file holding a copy of `real.txt` instead of a symlink to it.
        let extracted = out.join("proj/proj");
        assert!(!is_symlink(&extracted.join("link")), "{archive_type:?}");
        assert_eq!(
            fs::read_to_string(extracted.join("link")).unwrap(),
            "real",
            "{archive_type:?}"
        );
        assert!(is_symlink(&proj.join("link")), "source link is untouched");
    }
}

/// A 7z made by 7-Zip itself, with `hello.txt` and `nested/data.txt` in it.
fn sevenz_fixture(tmp: &Path, name: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
    let archive = tmp.join(name);
    fs::write(&archive, bytes).unwrap();
    let out = tmp.join("out");
    fs::create_dir(&out).unwrap();
    (archive, out)
}

#[test(compio::test)]
async fn an_archive_whose_name_is_not_utf8_is_extracted_into_a_folder_of_that_name() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempdir().unwrap();
    let source = tmp.path().join("a.txt");
    write(&source, "alpha", 0o644);
    let packed = tmp.path().join("packed.tgz");
    perform(compress_op(&[&source], &packed, ArchiveType::Tgz))
        .await
        .ok();
    let archive = tmp.path().join(OsStr::from_bytes(b"caf\xe9.tar.gz"));
    fs::rename(&packed, &archive).unwrap();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();

    let done = perform(extract_op(&archive, &out, None)).await.ok();

    let folder = out.join(OsStr::from_bytes(b"caf\xe9"));
    assert_eq!(done.selected, std::slice::from_ref(&folder));
    assert_eq!(fs::read(folder.join("a.txt")).unwrap(), b"alpha");
}

/// Two names in one folder that read the same once shown to the user.
#[test(compio::test)]
async fn deleting_or_renaming_one_of_two_look_alike_names_leaves_the_other() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    // Permanent deletion runs on tokio's blocking pool
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let [chosen, other] = [b"caf\xe9", b"caf\xe8"].map(|name| Path::new(OsStr::from_bytes(name)));
    for delete in [true, false] {
        let tmp = tempdir().unwrap();
        write(&tmp.path().join(chosen), "chosen", 0o644);
        write(&tmp.path().join(other), "other", 0o644);
        let from = tmp.path().join(chosen);
        let mut expected = BTreeMap::from([(other.to_path_buf(), file("other", 0o644))]);
        perform(if delete {
            Operation::PermanentlyDelete {
                paths: Box::new([from]),
            }
        } else {
            expected.insert("café".into(), file("chosen", 0o644));
            rename_op(&from, &tmp.path().join("café"))
        })
        .await
        .ok();
        assert_eq!(snapshot(tmp.path()), expected);
    }

    // The name confirmed as it was shown
    let tmp = tempdir().unwrap();
    let from = tmp.path().join(chosen);
    write(&from, "chosen", 0o644);
    perform(rename_op(&from, &from)).await.ok();
    assert_eq!(fs::read(&from).unwrap(), b"chosen");
}

#[test(compio::test)]
async fn extract_7z_unpacks_the_fixture_into_its_own_folder() {
    let tmp = tempdir().unwrap();
    let (archive, out) = sevenz_fixture(
        tmp.path(),
        "fixture.7z",
        include_bytes!("../../samples/archive/fixture.7z"),
    );

    let seen = perform_counting(extract_op(&archive, &out, None)).await;

    let extracted = out.join("fixture");
    assert_eq!(
        fs::read_to_string(extracted.join("hello.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(extracted.join("nested/data.txt")).unwrap(),
        "nested data\n"
    );
    assert_eq!(snapshot(&out).len(), 4, "{:?}", snapshot(&out));
    assert_eq!(seen.total_files, Some(2));
    assert_eq!(seen.files_done, 2);
    assert_eq!(seen.total_bytes, Some(18));
    assert_eq!(seen.bytes_done, 18);
}

#[test(compio::test)]
async fn extract_7z_that_cannot_be_read_says_why_and_leaves_nothing() {
    let tmp = tempdir().unwrap();
    let (archive, out) = sevenz_fixture(
        tmp.path(),
        "fixture.7z",
        include_bytes!("../../samples/archive/fixture-deflate64.7z"),
    );

    let outcome = perform(extract_op(&archive, &out, None)).await;

    let error = outcome.result.unwrap_err().to_string();
    assert!(
        error.contains("DEFLATE64") && error.contains("cannot be read"),
        "{error}"
    );
    assert!(snapshot(&out).is_empty(), "{:?}", snapshot(&out));
}

#[test(compio::test)]
async fn encrypted_7z_requires_its_password_to_extract() {
    let tmp = tempdir().unwrap();
    let (archive, out) = sevenz_fixture(
        tmp.path(),
        "fixture.7z",
        include_bytes!("../../samples/archive/fixture-encrypted.7z"),
    );

    for password in [None, Some("wrong")] {
        let outcome = perform(extract_op(&archive, &out, password)).await;
        assert!(matches!(
            outcome.result,
            Err(OperationError {
                kind: OperationErrorType::ExtractPasswordRequired(progress),
                ..
            }) if progress.next_archive == 0
        ));
        assert!(snapshot(&out).is_empty());
    }
    perform(extract_op(&archive, &out, Some("password")))
        .await
        .ok();
    assert_eq!(
        fs::read_to_string(out.join("fixture/nested/data.txt")).unwrap(),
        "nested data\n"
    );
}

#[test(compio::test)]
async fn extract_rar_unpacks_the_fixture_into_its_own_folder() {
    assert!(crate::libarchive::available(), "libarchive.so.13 is needed");
    let tmp = tempdir().unwrap();
    // RAR5 made by WinRAR, with test.bin compressed in it
    let (archive, out) = sevenz_fixture(
        tmp.path(),
        "fixture.rar",
        include_bytes!("../../samples/archive/fixture-rar5.rar"),
    );

    let seen = perform_counting(extract_op(&archive, &out, None)).await;

    assert_eq!(
        fs::metadata(out.join("fixture/test.bin")).unwrap().len(),
        1200
    );
    assert_eq!(snapshot(&out).len(), 2, "{:?}", snapshot(&out));
    assert_eq!(seen.files_done, 1);
}

#[test(compio::test)]
async fn extract_encrypted_rar_says_why_and_leaves_nothing() {
    assert!(crate::libarchive::available(), "libarchive.so.13 is needed");
    let tmp = tempdir().unwrap();
    // a.txt comes before the first encrypted file, and is unpacked before that fails
    let (archive, out) = sevenz_fixture(
        tmp.path(),
        "fixture.rar",
        include_bytes!("../../samples/archive/fixture-rar5-encrypted.rar"),
    );

    let outcome = perform(extract_op(&archive, &out, Some("anything"))).await;

    let error = outcome.result.unwrap_err().to_string();
    assert!(
        error.contains("encrypted RAR archives cannot be read"),
        "{error}"
    );
    assert!(snapshot(&out).is_empty(), "{:?}", snapshot(&out));
}

#[test(compio::test)]
async fn zip_with_password_requires_that_password_to_extract() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let before = snapshot(&proj);
    let archive = tmp.path().join("proj.zip");
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();

    perform(Operation::Compress {
        paths: vec![proj.clone()],
        to: archive.clone(),
        archive_type: ArchiveType::Zip,
        level: CompressionLevel::default(),
        threads: CompressionThreads::default(),
        password: Some(Password("s3cret".into())),
    })
    .await
    .ok();

    let missing = perform(extract_op(&archive, &out, None)).await;
    assert!(matches!(
        missing.result,
        Err(OperationError {
            kind: OperationErrorType::ExtractPasswordRequired(progress),
            ..
        }) if progress.next_archive == 0
    ));
    let wrong = perform(extract_op(&archive, &out, Some("wrong"))).await;
    assert!(matches!(
        wrong.result,
        Err(OperationError {
            kind: OperationErrorType::ExtractPasswordRequired(progress),
            ..
        }) if progress.next_archive == 0
    ));

    assert!(snapshot(&out).is_empty());

    // Retrying with the right password gets the name the failed attempts did not take
    perform(extract_op(&archive, &out, Some("s3cret")))
        .await
        .ok();
    // Contents and modes of the files survive the encrypted round trip.
    let extracted = snapshot(&out.join("proj/proj"));
    assert_eq!(
        extracted[Path::new("readme.txt")],
        before[Path::new("readme.txt")]
    );
    assert_eq!(
        extracted[Path::new("sub/run.sh")],
        before[Path::new("sub/run.sh")]
    );
}

/// Extract `archive` into a new directory below `tmp` and return what it contains.
async fn extracted(tmp: &Path, archive: &Path) -> BTreeMap<PathBuf, Entry> {
    let out = tmp.join("extracted");
    fs::create_dir(&out).unwrap();
    perform(extract_op(archive, &out, None)).await.ok();
    snapshot(&out)
}

#[test(compio::test)]
async fn compress_to_free_name_round_trips_through_extract() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("proj/sub")).unwrap();
        write(&src.join("proj/readme.txt"), "hello", 0o644);
        write(&src.join("proj/sub/run.sh"), "#!/bin/sh\n", 0o755);
        let archive = src.join(format!("proj{}", archive_type.extension()));

        let sel = perform(compress_op(&[&src.join("proj")], &archive, *archive_type))
            .await
            .ok();

        // The free name is used as is, nothing else is left behind.
        assert_eq!(sel.selected, vec![archive.clone()], "{archive_type:?}");
        assert_eq!(fs::read_dir(&src).unwrap().count(), 2, "{archive_type:?}");

        let got = extracted(tmp.path(), &archive).await;
        let want = snapshot(&src.join("proj"));
        let root = PathBuf::from("proj/proj");
        assert_eq!(got[&root.join("readme.txt")], want[Path::new("readme.txt")]);
        assert_eq!(got[&root.join("sub/run.sh")], want[Path::new("sub/run.sh")]);
        assert_eq!(got.len(), 5, "{archive_type:?}: {got:?}");
    }
}

fn taken_message(name: &str) -> String {
    format!("\"{name}\" already exists and was not replaced. Choose another archive name.")
}

#[test(compio::test)]
async fn compress_to_a_taken_name_fails_and_replaces_nothing() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("a.txt");
        write(&source, "a", 0o644);
        let name = format!("a{}", archive_type.extension());
        let archive = tmp.path().join(&name);
        let op = compress_op(&[&source], &archive, *archive_type);

        // A file, a folder and a link to nowhere all take the name.
        for taken in ["file", "folder", "broken link"] {
            match taken {
                "file" => write(&archive, "not really an archive", 0o644),
                "folder" => fs::create_dir(&archive).unwrap(),
                _ => symlink("nowhere", &archive).unwrap(),
            }
            let before = snapshot(tmp.path());

            let out = perform(op.clone()).await;
            assert_eq!(out.replace_requests, 0);
            let msg = out.err();

            assert_eq!(plain(&msg), taken_message(&name), "{taken}");
            assert_eq!(snapshot(tmp.path()), before, "{archive_type:?} {taken}");
            if taken == "folder" {
                fs::remove_dir(&archive).unwrap();
            } else {
                fs::remove_file(&archive).unwrap();
            }
        }

        // The same request succeeds once the name is free.
        let sel = perform(op).await.ok();
        assert_eq!(sel.selected, vec![archive], "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn compress_name_taken_while_writing_is_not_replaced() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("a.txt");
        write(&source, "a", 0o644);
        let name = format!("a{}", archive_type.extension());
        let archive = tmp.path().join(&name);

        // Paused, the operation stops after creating its staging file. Take the name then.
        let controller = Controller::default();
        controller.pause();
        let other = std::thread::spawn({
            let (controller, dir, archive) = (
                controller.clone(),
                tmp.path().to_path_buf(),
                archive.clone(),
            );
            move || {
                let staging = || {
                    fs::read_dir(&dir).unwrap().any(|entry| {
                        let name = entry.unwrap().file_name();
                        name.to_string_lossy().starts_with(".astrofarer-archive-")
                    })
                };
                let started = std::time::Instant::now();
                while !staging() && started.elapsed().as_secs() < 30 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let seen = staging();
                write(&archive, "taken meanwhile", 0o644);
                controller.unpause();
                seen
            }
        });

        let out = perform_controlled(
            compress_op(&[&source], &archive, *archive_type),
            ReplaceResult::Cancel,
            controller,
        )
        .await;

        assert!(other.join().unwrap(), "{archive_type:?}: no staging file");
        assert_eq!(plain(&out.err()), taken_message(&name));
        assert_eq!(fs::read(&archive).unwrap(), b"taken meanwhile");
        // No staging file or "(copy N)" archive is left.
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }
}

#[test(compio::test)]
async fn compress_rejects_an_item_selected_twice() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let proj = project_tree(tmp.path());
        let readme = proj.join("readme.txt");
        let sub = proj.join("sub");
        let archive = tmp.path().join(format!("proj{}", archive_type.extension()));
        let before = snapshot(tmp.path());

        for (roots, duplicate) in [
            (vec![&proj, &readme], "proj/readme.txt"),
            (vec![&readme, &proj], "proj/readme.txt"),
            (vec![&proj, &sub], "proj/sub"),
            (vec![&readme, &readme], "readme.txt"),
        ] {
            let roots: Vec<&Path> = roots.into_iter().map(PathBuf::as_path).collect();
            let msg = perform(compress_op(&roots, &archive, *archive_type))
                .await
                .err();

            assert_eq!(
                plain(&msg),
                format!(
                    "\"{duplicate}\" would be added to the archive more than once. Select each \
                     item only once, without also selecting items inside a selected folder."
                ),
                "{archive_type:?}"
            );
            assert_eq!(snapshot(tmp.path()), before, "{archive_type:?} {duplicate}");
        }

        // Without the overlap the same name is still free to use.
        let sel = perform(compress_op(&[&proj], &archive, *archive_type))
            .await
            .ok();
        assert_eq!(sel.selected, vec![archive], "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn compress_missing_source_fails_and_leaves_no_archive_or_staging_file() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let archive = tmp.path().join(format!("a{}", archive_type.extension()));

        let msg = perform(compress_op(
            &[&tmp.path().join("missing")],
            &archive,
            *archive_type,
        ))
        .await
        .err();

        assert!(
            msg.contains("No such file or directory"),
            "{archive_type:?}: {msg}"
        );
        assert!(snapshot(tmp.path()).is_empty(), "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn compress_failing_part_way_leaves_no_archive_or_staging_file() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        // The first source is archived before the second one is found to be missing.
        write(&tmp.path().join("a.txt"), "a", 0o644);
        let archive = tmp.path().join(format!("a{}", archive_type.extension()));
        let before = snapshot(tmp.path());

        let msg = perform(compress_op(
            &[&tmp.path().join("a.txt"), &tmp.path().join("missing")],
            &archive,
            *archive_type,
        ))
        .await
        .err();

        assert!(
            msg.contains("No such file or directory"),
            "{archive_type:?}: {msg}"
        );
        assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");
    }
}

/// The one temporary file or folder left in `dir`.
fn leftover(dir: &Path) -> PathBuf {
    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".part"))
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    left[0].clone()
}

/// The error of an operation that lost `destination` at `stage`, which names both.
fn assert_names_stage(message: &str, stage: Stage, destination: &Path) {
    let start = match stage {
        Stage::Create => "Couldn't create temporary data for",
        Stage::Write => "Writing to",
        Stage::Save => "Saving",
        Stage::Publish => "Moving the finished result to",
    };
    let first = plain(message.lines().next().unwrap());
    assert!(first.starts_with(start), "{stage:?}: {message}");
    assert!(!first.contains(".astrofarer-"), "{stage:?}: {message}");
    let quoted = format!("\"{}\"", destination.display());
    assert!(first.contains(&quoted), "{stage:?}: {message}");
    assert!(
        first.contains("Transport endpoint is not connected"),
        "{stage:?}: {message}"
    );
}

/// The error of an extraction that lost `destination` at `stage` while working on an item of the
/// archive of [`project_tree`]. Which item comes first depends on the drive.
fn assert_names_item(message: &str, stage: Stage, destination: &Path) {
    let first = plain(message.lines().next().unwrap());
    let (action, rest) = first.split_once(" \"proj/").expect(message);
    assert_eq!(
        action,
        if stage == Stage::Save {
            "Saving"
        } else {
            "Writing"
        }
    );
    let (item, rest) = rest.split_once('"').expect(message);
    assert!(!item.is_empty(), "{message}");
    assert_eq!(
        rest,
        format!(
            " from the archive to \"{}\" failed: {}",
            destination.display(),
            std::io::Error::from_raw_os_error(libc::ENOTCONN)
        )
    );
}

/// The message of `result`, which has to tell that exactly `left` remains.
fn assert_reports_leftover(result: Selection, left: &Path) -> String {
    let error = result.expect_err("the operation must fail");
    let OperationErrorType::LeftBehind { ref note, .. } = error.kind else {
        panic!("no leftover reported: {error}");
    };
    let expected = fl!("temporary-left-behind", path = left.display().to_string());
    assert_eq!(note, &expected);
    error.to_string()
}

#[test(compio::test)]
async fn disconnect_during_compression_keeps_sources_and_names_the_leftover() {
    for archive_type in ArchiveType::all() {
        for stage in [Stage::Create, Stage::Write, Stage::Save, Stage::Publish] {
            let case = format!("{archive_type:?} {stage:?}");
            let tmp = tempdir().unwrap();
            let proj = project_tree(tmp.path());
            let before = snapshot(&proj);
            let mounted = tmp.path().join("mounted");
            fs::create_dir(&mounted).unwrap();
            let archive = mounted.join(format!("proj{}", archive_type.extension()));
            let op = compress_op(&[&proj], &archive, *archive_type);

            let storage = Disconnect::at(stage, &mounted);
            let result = perform(op.clone()).await.result;
            assert!(storage.happened(), "{case}");

            assert_eq!(snapshot(&proj), before, "{case}: sources changed");
            assert!(!archive.exists(), "{case}");
            let message = if stage == Stage::Create {
                assert!(snapshot(&mounted).is_empty(), "{case}");
                result.expect_err(&case).to_string()
            } else {
                assert_reports_leftover(result, &leftover(&mounted))
            };
            assert_names_stage(&message, stage, &archive);

            // Once the storage is back, running it again works and leaves the old file alone
            drop(storage);
            let left = snapshot(&mounted);
            perform(op).await.ok();
            assert!(archive.is_file(), "{case}");
            let mut after = snapshot(&mounted);
            after.remove(Path::new(archive.file_name().unwrap()));
            assert_eq!(after, left, "{case}");
            assert_eq!(snapshot(&proj), before, "{case}");
        }
    }
}

#[test(compio::test)]
async fn disconnect_during_extraction_keeps_the_archive_and_names_the_leftover() {
    use Stage::{Create, Publish, Save, Write};

    // The files of a TAR are written inside the library, where no disconnect can be simulated.
    // `extract_write_failure_names_the_item_and_the_destination` covers those with a real error.
    for (archive_type, stages) in [
        (ArchiveType::Zip, &[Create, Write, Save, Publish][..]),
        (ArchiveType::Tgz, &[Create, Save, Publish][..]),
        (ArchiveType::TarZst, &[Save][..]),
    ] {
        for &stage in stages {
            let case = format!("{archive_type:?} {stage:?}");
            let tmp = tempdir().unwrap();
            let proj = project_tree(tmp.path());
            let archive = tmp.path().join(format!("proj{}", archive_type.extension()));
            perform(compress_op(&[&proj], &archive, archive_type))
                .await
                .ok();
            let bytes = fs::read(&archive).unwrap();
            let mounted = tmp.path().join("mounted");
            fs::create_dir(&mounted).unwrap();
            let op = extract_op(&archive, &mounted, None);

            let storage = Disconnect::at(stage, &mounted);
            let result = perform(op.clone()).await.result;
            assert!(storage.happened(), "{case}");

            assert_eq!(fs::read(&archive).unwrap(), bytes, "{case}");
            assert!(!mounted.join("proj").exists(), "{case}");
            let message = if stage == Create {
                assert!(snapshot(&mounted).is_empty(), "{case}");
                result.expect_err(&case).to_string()
            } else {
                assert_reports_leftover(result, &leftover(&mounted))
            };
            if archive_type == ArchiveType::Zip && matches!(stage, Write | Save) {
                assert_names_item(&message, stage, &mounted);
            } else {
                assert_names_stage(&message, stage, &mounted);
            }

            drop(storage);
            let sel = perform(op).await.ok();
            assert_eq!(sel.selected, vec![mounted.join("proj")], "{case}");
            assert_eq!(snapshot(&mounted.join("proj/proj")), snapshot(&proj));
        }
    }
}

mod final_write_failure {
    //! Real write errors from the kernel's file size limit, such as on the last byte of an
    //! archive. The limit applies to a whole process, so the failing operation runs in a child copy
    //! of this test binary.

    use test_log::test;

    use super::*;

    const ARCHIVE_VAR: &str = "ASTROFARER_TEST_SIZE_LIMITED_ARCHIVE";
    const LIMIT_VAR: &str = "ASTROFARER_TEST_SIZE_LIMIT";

    #[test(compio::test)]
    async fn compress_failing_on_its_last_byte_publishes_nothing_and_can_be_retried() {
        for archive_type in ArchiveType::all() {
            let tmp = tempdir().unwrap();
            let source = tmp.path().join("a.txt");
            write(&source, "a", 0o644);
            let archive = tmp.path().join(format!("a{}", archive_type.extension()));
            let compress = || perform(compress_op(&[&source], &archive, *archive_type));

            // Learn how long the finished archive is.
            compress().await.ok();
            let size = fs::metadata(&archive).unwrap().len();
            fs::remove_file(&archive).unwrap();
            let before = snapshot(tmp.path());

            run_limited("size_limited_child_compress", &archive, size - 1);
            // Neither the archive nor its staging file is left.
            assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");

            compress().await.ok();
            assert_eq!(fs::metadata(&archive).unwrap().len(), size);
        }
    }

    /// Runs `child` in a copy of this test binary, with `path` and `limit` in its environment.
    fn run_limited(child: &str, path: &Path, limit: u64) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--test-threads=1", "--nocapture", child])
            .env(ARCHIVE_VAR, path)
            .env(LIMIT_VAR, limit.to_string())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{child} {path:?}: child failed:\n{stdout}\n{stderr}"
        );
    }

    /// Performs `op` while no file can grow past `LIMIT_VAR` bytes.
    async fn perform_limited(op: Operation) -> Outcome {
        let limit: libc::rlim_t = std::env::var(LIMIT_VAR).unwrap().parse().unwrap();
        let mut unlimited = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls only change how this child process is limited, and the pointers are
        // to live `rlimit` values. Ignoring SIGXFSZ turns an oversized write into an error.
        unsafe {
            assert_ne!(libc::signal(libc::SIGXFSZ, libc::SIG_IGN), libc::SIG_ERR);
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut unlimited), 0);
            let limited = libc::rlimit {
                rlim_cur: limit,
                ..unlimited
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limited), 0);
        }

        let out = perform(op).await;

        // SAFETY: as above; lets the test harness write files again.
        unsafe {
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &unlimited), 0);
        }
        out
    }

    #[test(compio::test)]
    async fn extract_write_failure_names_the_item_and_the_destination() {
        for archive_type in ArchiveType::all() {
            let tmp = tempdir().unwrap();
            let source = tmp.path().join("sub");
            fs::create_dir(&source).unwrap();
            write(&source.join("a.txt"), &"a".repeat(4096), 0o644);
            let archive = tmp.path().join(format!("a{}", archive_type.extension()));
            perform(compress_op(&[&source], &archive, *archive_type))
                .await
                .ok();
            fs::create_dir(tmp.path().join("out")).unwrap();
            let before = snapshot(tmp.path());

            run_limited("size_limited_child_extract", &archive, 1000);

            assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");
        }
    }

    /// Only meaningful inside the child process started above; a no-op otherwise.
    #[test(compio::test)]
    #[ignore = "runs only in the child process that its parent test starts"]
    async fn size_limited_child_extract() {
        let Some(archive) = std::env::var_os(ARCHIVE_VAR).map(PathBuf::from) else {
            return;
        };
        let out = archive.with_file_name("out");

        let msg = perform_limited(extract_op(&archive, &out, None))
            .await
            .err();

        let expected = fl!(
            "extract-item-write-failed",
            item = "sub/a.txt",
            path = out.display().to_string(),
            error = std::io::Error::from_raw_os_error(libc::EFBIG).to_string()
        );
        assert_eq!(msg, expected);
    }

    /// Only meaningful inside the child process started above; a no-op otherwise.
    #[test(compio::test)]
    #[ignore = "runs only in the child process that its parent test starts"]
    async fn size_limited_child_compress() {
        let Some(archive) = std::env::var_os(ARCHIVE_VAR).map(PathBuf::from) else {
            return;
        };
        let name = archive.file_name().unwrap().to_str().unwrap();
        let archive_type = *ArchiveType::all()
            .iter()
            .find(|archive_type| name.ends_with(archive_type.extension()))
            .unwrap();

        let source = archive.with_file_name("a.txt");
        let out = perform_limited(compress_op(&[&source], &archive, archive_type)).await;

        let msg = out.err();
        assert!(plain(&msg).starts_with("Writing to \""), "{msg}");
        assert!(msg.contains("File too large"), "{msg}");
    }
}

#[test(compio::test)]
async fn compress_cancelled_leaves_no_archive_or_staging_file() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        write(&tmp.path().join("a.txt"), "a", 0o644);
        let archive = tmp.path().join(format!("a{}", archive_type.extension()));
        let before = snapshot(tmp.path());

        // Cancelled before the first source is read, i.e. after the staging file exists.
        let controller = Controller::default();
        controller.cancel();
        let out = perform_controlled(
            compress_op(&[&tmp.path().join("a.txt")], &archive, *archive_type),
            ReplaceResult::Cancel,
            controller,
        )
        .await;

        assert!(out.result.is_err(), "{archive_type:?}");
        assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");
    }
}

/// Time every checkpoint of a slowed operation takes.
const SLOWED_STEP: Duration = Duration::from_millis(20);

/// Size of the one large file of the cancellation tests: 64 steps or more.
const LARGE_ENTRY: usize = 8 * 1024 * 1024;

/// Runs `op`, slowed down inside `dir`, and cancels it once it has made a few more steps after
/// `reached` first holds. Checks that it stopped there.
async fn cancel_when(
    dir: &Path,
    op: Operation,
    reached: impl Fn() -> bool + Send + 'static,
    case: &str,
) {
    let slow = Throttle::new(dir, SLOWED_STEP);
    let steps = slow.checkpoints();
    let controller = Controller::default();
    // Tells the throttle that this operation works in `dir` before it reports a path itself
    controller.set_files(0, 0, Some(dir.to_path_buf()));
    let canceller = std::thread::spawn({
        let (controller, steps) = (controller.clone(), steps.clone());
        move || {
            let started = Instant::now();
            let waiting = || started.elapsed().as_secs() < 30 && !controller.is_cancelled();
            while !reached() && waiting() {
                std::thread::sleep(Duration::from_millis(2));
            }
            let seen = reached();
            let from = steps.load(Ordering::SeqCst);
            while steps.load(Ordering::SeqCst) < from + 5 && waiting() {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Still at the same stage, not past it
            let seen = seen && reached();
            let at = steps.load(Ordering::SeqCst);
            controller.cancel();
            (seen, at)
        }
    });

    let out = perform_controlled(op, ReplaceResult::Cancel, controller.clone()).await;

    let (seen, at) = canceller.join().unwrap();
    assert!(seen, "{case}: the stage to cancel in was not observed");
    assert!(out.result.is_err(), "{case}: not stopped");
    assert!(controller.is_cancelled(), "{case}");
    // At most the step in progress and the one that refuses to go on
    let after = steps.load(Ordering::SeqCst) - at;
    assert!(after <= 3, "{case}: {after} steps after cancellation");
}

/// The staging file or folder of an operation writing into `dir`.
fn staging_in(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(".astrofarer-")
        })
}

#[test(compio::test)]
async fn cancelling_compression_of_a_large_file_stops_and_removes_the_partial_archive() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("large");
        fs::write(&source, vec![0; LARGE_ENTRY]).unwrap();
        let archive = tmp
            .path()
            .join(format!("large{}", archive_type.extension()));
        let before = snapshot(tmp.path());

        // The staging file exists, and the only entry is being added
        let dir = tmp.path().to_path_buf();
        cancel_when(
            tmp.path(),
            compress_op(&[&source], &archive, *archive_type),
            move || staging_in(&dir).is_some(),
            &format!("{archive_type:?}"),
        )
        .await;

        assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn cancelling_compression_while_gathering_paths_writes_nothing() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let folder = tmp.path().join("many");
        fs::create_dir(&folder).unwrap();
        for i in 0..200 {
            fs::write(folder.join(i.to_string()), "x").unwrap();
        }
        let archive = tmp.path().join(format!("many{}", archive_type.extension()));
        let before = snapshot(tmp.path());

        // No staging file yet: the folder is still being listed
        let dir = tmp.path().to_path_buf();
        cancel_when(
            tmp.path(),
            compress_op(&[&folder], &archive, *archive_type),
            move || staging_in(&dir).is_none(),
            &format!("{archive_type:?}"),
        )
        .await;

        assert_eq!(snapshot(tmp.path()), before, "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn cancelling_extraction_of_a_large_file_stops_and_removes_the_partial_folder() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("large");
        // Compresses so well that the whole archive is only a few reads long
        fs::write(&source, vec![0; LARGE_ENTRY]).unwrap();
        let archive = tmp
            .path()
            .join(format!("large{}", archive_type.extension()));
        perform(compress_op(&[&source], &archive, *archive_type))
            .await
            .ok();
        let out = occupied_destination(tmp.path(), "large");
        let before = snapshot(&out);

        // Part of the file has been written to the staging folder
        let dir = out.clone();
        let part_written = move || {
            staging_in(&dir)
                .and_then(|staging| fs::metadata(staging.join("folder/large")).ok())
                .is_some_and(|file| file.len() > 0 && file.len() < LARGE_ENTRY as u64)
        };
        cancel_when(
            tmp.path(),
            extract_op(&archive, &out, None),
            part_written,
            &format!("{archive_type:?}"),
        )
        .await;

        assert_eq!(snapshot(&out), before, "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn compress_into_sibling_folder_round_trips_through_extract() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let other = tmp.path().join("other");
        let target = tmp.path().join("target");
        fs::create_dir(&other).unwrap();
        fs::create_dir(&target).unwrap();
        let proj = project_tree(&other);
        write(&other.join("a.txt"), "a", 0o644);
        let before = snapshot(&other);
        let archive = target.join(format!("proj{}", archive_type.extension()));
        let op = compress_op(&[&proj, &other.join("a.txt")], &archive, *archive_type);

        // An interrupted attempt leaves nothing behind, so a retry gets the requested name.
        let controller = Controller::default();
        controller.cancel();
        let out = perform_controlled(op.clone(), ReplaceResult::Cancel, controller).await;
        assert!(out.result.is_err(), "{archive_type:?}");
        assert!(snapshot(&target).is_empty(), "{archive_type:?}");

        let sel = perform(op).await.ok();
        assert_eq!(sel.selected, vec![archive.clone()], "{archive_type:?}");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
        assert_eq!(snapshot(&other), before, "{archive_type:?}");

        // Entry names start at the selected roots, with no part of either folder's path.
        let got = extracted(tmp.path(), &archive).await;
        let mut want: BTreeMap<_, _> = before
            .into_iter()
            .map(|(path, entry)| (Path::new("proj").join(path), entry))
            .collect();
        // Extraction itself adds the folder named after the archive.
        want.insert("proj".into(), Entry::Dir);
        assert_eq!(got, want, "{archive_type:?}");
    }
}

#[test(compio::test)]
async fn compress_roots_from_different_folders_keeps_them_apart() {
    for archive_type in ArchiveType::all() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        let target = tmp.path().join("target");
        fs::create_dir_all(src.join("one")).unwrap();
        fs::create_dir_all(src.join("two")).unwrap();
        fs::create_dir(&target).unwrap();
        write(&src.join("one/a.txt"), "1", 0o644);
        write(&src.join("two/a.txt"), "2", 0o644);
        let archive = target.join(format!("a{}", archive_type.extension()));

        perform(compress_op(
            &[&src.join("one/a.txt"), &src.join("two/a.txt")],
            &archive,
            *archive_type,
        ))
        .await
        .ok();

        // Same-named roots are told apart by their path below the folder they share.
        let got = extracted(tmp.path(), &archive).await;
        let files: Vec<_> = got
            .iter()
            .filter(|(path, _)| path.ends_with("a.txt"))
            .collect();
        assert_eq!(
            files,
            [
                (&PathBuf::from("a/one/a.txt"), &file("1", 0o644)),
                (&PathBuf::from("a/two/a.txt"), &file("2", 0o644)),
            ],
            "{archive_type:?}"
        );
    }
}

#[test(compio::test)]
async fn compress_into_read_only_directory_fails() {
    let tmp = tempdir().unwrap();
    let ro = tmp.path().join("ro");
    fs::create_dir(&ro).unwrap();
    write(&ro.join("a.txt"), "a", 0o644);
    let before = snapshot(&ro);
    read_only!(&ro);

    for archive_type in ArchiveType::all() {
        let archive = ro.join(format!("a{}", archive_type.extension()));
        let msg = perform(compress_op(&[&ro.join("a.txt")], &archive, *archive_type))
            .await
            .err();
        assert!(msg.contains("Permission denied"), "{archive_type:?}: {msg}");
    }
    assert_eq!(snapshot(&ro), before);
}

#[test(compio::test)]
async fn extract_into_existing_directory_name_picks_a_numbered_directory() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let archive = tmp.path().join("proj.zip");
    perform(compress_op(&[&proj], &archive, ArchiveType::Zip))
        .await
        .ok();
    let out = tmp.path().join("out");
    fs::create_dir_all(out.join("proj")).unwrap();
    write(&out.join("proj/existing.txt"), "keep", 0o644);

    let out_run = perform(extract_op(&archive, &out, None)).await;
    // Unlike copy and move, there is no replace dialog: a fresh directory is used.
    assert_eq!(out_run.replace_requests, 0);
    let sel = out_run.ok();

    let numbered = out.join(format!("proj ({} 1)", fl!("copy_noun")));
    assert_eq!(sel.selected, vec![numbered.clone()]);
    assert_eq!(snapshot(&numbered.join("proj")), snapshot(&proj));
    assert_eq!(
        fs::read_to_string(out.join("proj/existing.txt")).unwrap(),
        "keep"
    );
    assert!(!out.join("proj/proj").exists());
}

#[test(compio::test)]
async fn extract_missing_or_invalid_archives_fail() {
    let tmp = tempdir().unwrap();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    write(&tmp.path().join("broken.zip"), "this is not a zip", 0o644);
    write(&tmp.path().join("notes.txt"), "plain text", 0o644);

    let msg = perform(extract_op(&tmp.path().join("missing.zip"), &out, None))
        .await
        .err();
    assert!(msg.contains("No such file or directory"), "{msg}");

    let msg = perform(extract_op(&tmp.path().join("broken.zip"), &out, None))
        .await
        .err();
    assert!(!msg.is_empty());

    let msg = perform(extract_op(&tmp.path().join("notes.txt"), &out, None))
        .await
        .err();
    assert!(
        plain(&msg).contains("\"notes.txt\" is not a supported archive."),
        "{msg}"
    );

    assert!(snapshot(&out).is_empty());
}

#[test(compio::test)]
async fn extract_into_read_only_directory_fails() {
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let archives: Vec<_> = ArchiveType::all()
        .iter()
        .map(|t| (*t, tmp.path().join(format!("proj{}", t.extension()))))
        .collect();
    for (archive_type, archive) in &archives {
        perform(compress_op(&[&proj], archive, *archive_type))
            .await
            .ok();
    }
    read_only!(&out);

    for (archive_type, archive) in &archives {
        let msg = perform(extract_op(archive, &out, None)).await.err();
        assert!(msg.contains("Permission denied"), "{archive_type:?}: {msg}");
    }
    assert!(snapshot(&out).is_empty());
}

/// A TAR of two files, the second larger than the first.
fn two_file_tar() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [("one", vec![b'1'; 600]), ("two", vec![b'2'; 4000])] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, &data[..]).unwrap();
    }
    tar.into_inner().unwrap()
}

fn gzip_member(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[cfg(feature = "bzip2")]
fn bzip_stream(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write;

    let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// `tar` compressed as two parts with `compress`, the second starting at `at`, and joined as
/// parallel compressors do.
fn in_parts(tar: &[u8], at: usize, compress: fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    [compress(&tar[..at]), compress(&tar[at..])].concat()
}

#[test(compio::test)]
async fn archive_compressed_in_parts_extracts_every_file_wherever_it_is_split() {
    let tar = two_file_tar();
    type Compress = fn(&[u8]) -> Vec<u8>;
    let mut kinds: Vec<(&str, Compress)> = vec![("tar.gz", gzip_member)];
    #[cfg(feature = "bzip2")]
    kinds.push(("tar.bz2", bzip_stream));
    // In a header, at a block boundary, in the data of each file, among the end blocks
    for (extension, compress) in kinds {
        // The last case is a single part followed by zeros, as a backup to fixed-size records has
        let splits = [
            1,
            100,
            512,
            700,
            1536,
            1700,
            2048,
            4000,
            6144,
            7000,
            tar.len() - 1,
        ];
        let padded = [compress(&tar), vec![0; 20_000]].concat();
        let archives = (splits.into_iter())
            .map(|at| (at, in_parts(&tar, at, compress)))
            .chain([(tar.len(), padded)]);
        for (at, bytes) in archives {
            let tmp = tempdir().unwrap();
            let name = format!("parts.{extension}");
            let archive = tmp.path().join(&name);
            fs::write(&archive, bytes).unwrap();
            let out = tmp.path().join("out");
            fs::create_dir(&out).unwrap();

            perform(extract_op(&archive, &out, None)).await.ok();

            let files = snapshot(&out);
            let contents: Vec<_> = files
                .iter()
                .filter_map(|(path, entry)| match entry {
                    Entry::File { data, .. } => Some((path.clone(), data.clone())),
                    _ => None,
                })
                .collect();
            assert_eq!(contents.len(), 2, "{name} split at {at}: {files:?}");
            assert!(contents[0].0.ends_with("one") && contents[1].0.ends_with("two"));
            assert_eq!(
                contents[0].1,
                "1".repeat(600).into_bytes(),
                "{name} at {at}"
            );
            assert_eq!(
                contents[1].1,
                "2".repeat(4000).into_bytes(),
                "{name} at {at}"
            );
        }
    }
}

/// Archives that fail only after at least one of their files has been written, and some only
/// after all of them have.
fn damaged_archives() -> Vec<(&'static str, Vec<u8>)> {
    use std::io::Write;

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in [("one", "first file"), ("two", "second file")] {
        zip.start_file(name, stored).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    let mut zip = zip.finish().unwrap().into_inner();
    let at = zip.windows(11).position(|w| w == b"second file").unwrap();
    zip[at] = b'S';

    let tar = two_file_tar();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), Default::default());
    gzip.write_all(&tar).unwrap();
    let gzip = gzip.finish().unwrap();
    // The last eight bytes are the checksum and the length of the data
    let mut checksum = gzip.clone();
    checksum[gzip.len() - 8] ^= 1;

    let mut archives = vec![
        ("checksum.zip", zip),
        ("checksum.tar.gz", checksum),
        ("no-trailer.tar.gz", gzip[..gzip.len() - 8].to_vec()),
        ("cut.tar", tar[..3000].to_vec()),
    ];
    // A later part that is cut short or damaged, after all the files are written
    let gz_parts = in_parts(&tar, 6144, gzip_member);
    archives.push(("cut-part.tar.gz", gz_parts[..gz_parts.len() - 12].to_vec()));
    let mut flipped = gz_parts.clone();
    let at = flipped.len() - 5;
    flipped[at] ^= 1;
    archives.push(("part-checksum.tar.gz", flipped));
    #[cfg(feature = "bzip2")]
    {
        let bz_parts = in_parts(&tar, 6144, bzip_stream);
        archives.push(("cut-part.tar.bz2", bz_parts[..bz_parts.len() - 12].to_vec()));
        let mut flipped = bz_parts.clone();
        let at = flipped.len() - 3;
        flipped[at] ^= 0x10;
        archives.push(("part-checksum.tar.bz2", flipped));
    }
    #[cfg(feature = "bzip2")]
    {
        let mut bzip = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
        bzip.write_all(&tar).unwrap();
        let mut bzip = bzip.finish().unwrap();
        // The stream ends with its checksum
        let at = bzip.len() - 3;
        bzip[at] ^= 0x10;
        archives.push(("checksum.tar.bz2", bzip.clone()));
        bzip.truncate(bzip.len() / 2);
        archives.push(("cut.tar.bz2", bzip));
        archives.push(("empty.tar.bz2", Vec::new()));
        archives.push(("notes.tar.bz2", bzip_stream(b"a single compressed file")));
    }
    #[cfg(feature = "lzma-rust2")]
    {
        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), Default::default()).unwrap();
        xz.write_all(&tar).unwrap();
        let xz = xz.finish().unwrap();
        archives.push(("cut.tar.xz", xz[..xz.len() / 2].to_vec()));
        // The files are complete, and the index and footer after them are not
        archives.push(("no-footer.tar.xz", xz[..xz.len() - 12].to_vec()));
        let mut flipped = xz;
        let at = flipped.len() / 2;
        flipped[at] ^= 0x10;
        archives.push(("altered.tar.xz", flipped));
        archives.push(("empty.tar.xz", Vec::new()));
    }
    // Between two files, in place of a header
    let mut header = tar;
    header[1536] ^= 1;
    archives.push(("header.tar", header));
    archives
}

/// `<tmp>/out` holding a file and a folder with the name that `archive` would extract to.
fn occupied_destination(tmp: &Path, archive: &str) -> PathBuf {
    let out = tmp.join("out");
    let folder = out.join(super::get_directory_name(archive.as_ref()));
    fs::create_dir_all(&folder).unwrap();
    write(&folder.join("one"), "mine", 0o600);
    write(&out.join("two"), "also mine", 0o640);
    out
}

#[test(compio::test)]
async fn damaged_archive_leaves_the_destination_as_it_was() {
    for (name, bytes) in damaged_archives() {
        let tmp = tempdir().unwrap();
        let archive = tmp.path().join(name);
        fs::write(&archive, bytes).unwrap();
        let out = occupied_destination(tmp.path(), name);
        let before = snapshot(&out);

        let format = match name.split_once('.').unwrap().1 {
            "zip" => "a valid ZIP archive",
            "tar" => "a valid TAR archive",
            "tar.gz" => "a gzip-compressed TAR archive",
            "tar.bz2" => "a bzip2-compressed TAR archive",
            "tar.xz" => "an xz-compressed TAR archive",
            other => panic!("{other}"),
        };
        // A second attempt finds nothing left over from the first
        for _ in 0..2 {
            let message = perform(extract_op(&archive, &out, None)).await.err();
            assert_eq!(
                plain(&message),
                format!("\"{name}\" is damaged or is not {format}.")
            );
            assert_eq!(snapshot(&out), before, "{name}");
        }
    }
}

#[test(compio::test)]
async fn damaged_archive_keeps_the_complete_ones_before_it() {
    let tmp = tempdir().unwrap();
    let good = tmp.path().join("good.tar");
    fs::write(&good, two_file_tar()).unwrap();
    let bad = tmp.path().join("cut.tar");
    fs::write(&bad, &two_file_tar()[..3000]).unwrap();
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();

    perform(Operation::Extract {
        paths: Box::new([good, bad]),
        to: out.clone(),
        password: None,
        progress: Default::default(),
    })
    .await
    .err();

    let names: Vec<_> = snapshot(&out).into_keys().collect();
    assert_eq!(names, ["good", "good/one", "good/two"].map(PathBuf::from));
}

#[test(compio::test)]
async fn extraction_cancelled_part_way_leaves_the_destination_as_it_was() {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempdir().unwrap();
    // A pipe hands out the archive as slowly as the test likes
    let archive = tmp.path().join("slow.tar");
    let c_path = std::ffi::CString::new(archive.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a NUL-terminated string that outlives the call
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    // Opening for reading too does not wait for the other end
    let mut pipe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&archive)
        .unwrap();
    let out = occupied_destination(tmp.path(), "slow.tar");
    let before = snapshot(&out);

    let controller = Controller::default();
    let feed = {
        let (out, controller) = (out.clone(), controller.clone());
        std::thread::spawn(move || {
            let tar = two_file_tar();
            // All of the first file and part of the second
            pipe.write_all(&tar[..3000]).unwrap();
            let both_written = || {
                WalkDir::new(&out)
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_name() == "two" && e.depth() > 1)
                    .count()
                    == 1
            };
            let started = std::time::Instant::now();
            while !both_written() && started.elapsed().as_secs() < 30 {
                std::thread::yield_now();
            }
            let seen = both_written();
            controller.cancel();
            pipe.write_all(&tar[3000..3512]).unwrap();
            seen
        })
    };

    let run = perform_controlled(
        extract_op(&archive, &out, None),
        ReplaceResult::Cancel,
        controller.clone(),
    )
    .await;

    assert!(feed.join().unwrap(), "nothing was extracted before cancel");
    run.err();
    assert!(controller.is_cancelled());
    assert_eq!(snapshot(&out), before);
}

#[test(compio::test)]
async fn verify_can_be_paused_cancelled_and_run_again() {
    use std::io::Write;

    let tmp = tempdir().unwrap();
    // Several chunks to read in each format
    let data = vec![b'v'; 1024 * 1024];
    let zip = tmp.path().join("big.zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
    writer
        .start_file("big", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(&data).unwrap();
    writer.finish().unwrap();
    let tgz = tmp.path().join("big.tgz");
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        fs::File::create(&tgz).unwrap(),
        Default::default(),
    ));
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    tar.append_data(&mut header, "big", &data[..]).unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let before = snapshot(tmp.path());

    for path in [zip, tgz] {
        let op = Operation::Verify {
            path: path.clone(),
            password: None,
        };
        let throttle = Throttle::new(&path, Duration::from_millis(20));
        let checkpoints = throttle.checkpoints();
        let controller = Controller::default();
        let watch = {
            let controller = controller.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                let wait = |count| {
                    while checkpoints.load(Ordering::SeqCst) < count
                        && started.elapsed() < Duration::from_secs(30)
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                };
                wait(4);
                controller.pause();
                std::thread::sleep(Duration::from_millis(200));
                let paused_at = checkpoints.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(200));
                let still_at = checkpoints.load(Ordering::SeqCst);
                controller.cancel();
                (paused_at, still_at)
            })
        };
        perform_controlled(op.clone(), ReplaceResult::Cancel, controller.clone())
            .await
            .err();
        let (paused_at, still_at) = watch.join().unwrap();
        assert!(paused_at >= 4, "{paused_at}");
        assert_eq!(paused_at, still_at, "work went on while paused");
        assert!(controller.is_cancelled());
        assert_eq!(snapshot(tmp.path()), before);
        drop(throttle);

        // Nothing of the stopped run gets in the way of the next one
        let sel = perform(op).await.ok();
        assert!(sel.selected.is_empty() && sel.ignored.is_empty());
        assert_eq!(snapshot(tmp.path()), before);
    }
}

#[test(compio::test)]
async fn extract_of_a_name_made_of_dots_stays_inside_a_new_folder() {
    for name in [".zip", "..zip", "...zip"] {
        let tmp = tempdir().unwrap();
        let archive = tmp.path().join(name);
        fs::write(
            &archive,
            include_bytes!("../../samples/archive/fixture.zip"),
        )
        .unwrap();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        write(&out.join("hello.txt"), "mine", 0o644);

        let sel = perform(extract_op(&archive, &out, None)).await.ok();

        assert_eq!(sel.selected, vec![out.join(name)], "{name}");
        assert!(out.join(name).join("hello.txt").is_file());
        assert_eq!(
            fs::read_to_string(out.join("hello.txt")).unwrap(),
            "mine",
            "{name}"
        );
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2, "{name}");
    }
}

/// Drops the bidi isolation marks Fluent puts around arguments.
fn plain(text: &str) -> String {
    text.replace(['\u{2068}', '\u{2069}'], "")
}

#[test(compio::test)]
async fn failed_encrypted_operations_show_action_item_and_cause_only() {
    const PASSWORD: &str = "dummy-pw-4f9a";
    let tmp = tempdir().unwrap();
    let proj = project_tree(tmp.path());
    let out = tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let archive = tmp.path().join("proj.zip");

    let compress = Operation::Compress {
        paths: vec![proj.clone()],
        to: archive.clone(),
        archive_type: ArchiveType::Zip,
        level: CompressionLevel::default(),
        threads: CompressionThreads::default(),
        password: Some(Password(PASSWORD.into())),
    };
    assert_eq!(plain(&compress.failed_text()), "Couldn't compress \"proj\"");
    perform(compress).await.ok();

    // A wrong password is reported as "Password required", with the item named.
    let wrong = extract_op(&archive, &out, Some("wrong"));
    let cause = perform(wrong.clone()).await.err();
    let text = plain(&wrong.failed_message(&cause));
    assert_eq!(text, "Couldn't extract \"proj.zip\"\nPassword required");

    // A real failure with the right password: only action, item and cause show.
    read_only!(&out);
    let op = extract_op(&archive, &out, Some(PASSWORD));
    let cause = perform(op.clone()).await.err();
    let text = plain(&op.failed_message(&cause));
    assert!(
        text.starts_with("Couldn't extract \"proj.zip\"\n"),
        "{text}"
    );
    assert!(text.contains("Permission denied"), "{text}");
    for forbidden in [PASSWORD, "Extract {", "password", "paths:", "Some("] {
        assert!(!text.contains(forbidden), "{forbidden:?} in {text}");
    }
    assert!(format!("{op:?}").contains("password: Some(*)"), "{op:?}");
    assert!(!format!("{op:?}{op:#?}").contains(PASSWORD), "{op:#?}");
}

#[test]
fn failure_text_names_the_first_item_and_counts_the_rest() {
    let op = Operation::Copy {
        paths: vec![
            "/a/one.txt".into(),
            "/a/two.txt".into(),
            "/a/three.txt".into(),
        ],
        to: "/b".into(),
        verify: false,
    };
    assert_eq!(
        plain(&op.failed_message("No space left on device")),
        "Couldn't copy \"one.txt\" and 2 more\nNo space left on device"
    );
    let op = Operation::Rename {
        from: "/a/old.txt".into(),
        to: "/a/new.txt".into(),
    };
    assert_eq!(plain(&op.failed_text()), "Couldn't rename \"old.txt\"");
}
