use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::futures::{StreamExt, future};
use log::debug;
use tempfile::tempdir;
use test_log::test;
use tokio::sync;

use super::{Controller, Operation, OperationError, OperationSelection, ReplaceResult};
use crate::app::test_utils::{
    NAME_LEN, NUM_DIRS, NUM_FILES, NUM_HIDDEN, NUM_NESTED, empty_fs, filter_dirs, filter_files,
    simple_fs,
};
use crate::app::{DialogPage, Message};
use crate::archive::{ArchiveType, CompressionLevel, CompressionThreads};
use crate::fl;

/// A seekable sink that fails once `fail` is set, like a full disk or a file-size limit.
#[derive(Debug)]
struct FailingSink {
    data: io::Cursor<Vec<u8>>,
    fail: Rc<Cell<bool>>,
}

impl Write for FailingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail.get() {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "size limit reached",
            ));
        }
        self.data.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Seek for FailingSink {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

fn failing_sink() -> (FailingSink, Rc<Cell<bool>>) {
    let fail = Rc::new(Cell::new(false));
    let sink = FailingSink {
        data: io::Cursor::new(Vec::new()),
        fail: fail.clone(),
    };
    (sink, fail)
}

/// The payload is small enough to sit in the buffers until the archive is finished, so only
/// the finishing step can notice that the sink starts refusing data.
#[test]
fn finishing_tgz_reports_write_errors() {
    let build = || {
        let (sink, fail) = failing_sink();
        let mut archive =
            super::tgz_builder(sink, CompressionLevel::default(), Controller::default());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        archive
            .append_data(&mut header, "a.txt", &b"hello"[..])
            .unwrap();
        (archive, fail)
    };

    let (archive, _) = build();
    let finished = super::finish_tgz(archive).unwrap();
    assert!(finished.data.get_ref().starts_with(&[0x1f, 0x8b]));

    let (archive, fail) = build();
    fail.set(true);
    let err = super::finish_tgz(archive).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::StorageFull);
}

#[test]
fn finishing_tar_zst_reports_write_errors() {
    let build = || {
        let (sink, fail) = failing_sink();
        let mut archive =
            super::tar_zst_builder(sink, CompressionThreads::default(), Controller::default())
                .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        archive
            .append_data(&mut header, "a.txt", &b"hello"[..])
            .unwrap();
        (archive, fail)
    };

    let (archive, _) = build();
    let finished = super::finish_tar_zst(archive).unwrap();
    assert!(
        finished
            .data
            .get_ref()
            .starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
    );

    let (archive, fail) = build();
    fail.set(true);
    let err = super::finish_tar_zst(archive).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::StorageFull);
}

#[test]
fn finishing_zip_reports_write_errors() {
    let build = || {
        let (sink, fail) = failing_sink();
        let mut archive = zip::ZipWriter::new(io::BufWriter::new(sink));
        archive
            .start_file("a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(b"hello").unwrap();
        (archive, fail)
    };

    let (archive, _) = build();
    let finished = super::finish_zip(archive).unwrap();
    assert!(finished.data.get_ref().starts_with(b"PK"));

    let (archive, fail) = build();
    fail.set(true);
    assert!(super::finish_zip(archive).is_err());
}

/// Simple wrapper around `[Operation::Copy]`
pub async fn operation_copy(
    paths: Vec<PathBuf>,
    to: PathBuf,
) -> Result<OperationSelection, OperationError> {
    let id = fastrand::u64(0..u64::MAX);
    let (tx, mut rx) = mpsc::channel(1);
    let paths_clone = paths.clone();
    let to_clone = to.clone();

    // Wrap this into its own future so that it may be polled concurerntly with the message handler.
    let handle_copy = async move {
        Operation::Copy {
            paths: paths_clone,
            to: to_clone,
            verify: false,
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await
    };

    // Concurrently handling messages will prevent the mpsc channel from blocking when full.
    let handle_messages = async move {
        while let Some(msg) = rx.next().await {
            match msg {
                Message::DialogPush(DialogPage::Replace { tx, .. }, _id_to_focus) => {
                    debug!("[{id}] Replace request");
                    tx.send(ReplaceResult::Cancel)
                        .await
                        .expect("Sending a response to a replace request should succeed");
                }
                _ => unreachable!(
                    "Only [ `Message::PendingProgress`, `Message::DialogPush(DialogPage::Replace)` ] are sent from operation"
                ),
            }
        }
    };

    future::join(handle_messages, handle_copy).await.1
}

#[test(compio::test)]
async fn copy_file_to_same_location() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, 0, 1, 0, NAME_LEN)?;
    let path = fs.path();

    // Get the first file from the first directory
    let first_dir = filter_dirs(path)?
        .next()
        .expect("Should have at least one directory");
    let first_file = filter_files(&first_dir)?
        .next()
        .expect("Should have at least one file");

    // Duplicate that file
    let base_name = first_file
        .file_name()
        .and_then(|name| name.to_str())
        .expect("File name exists and is valid");
    debug!(
        "Duplicating {} in {}",
        first_file.display(),
        first_dir.display()
    );
    operation_copy(vec![first_file.clone()], first_dir.clone())
        .await
        .expect("Copy operation should have succeeded");

    assert!(first_file.exists(), "Original file should still exist");
    let expected = first_dir.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
    assert!(expected.exists(), "File should have been duplicated");

    Ok(())
}

#[test(compio::test)]
async fn copy_file_with_extension_to_same_loc() -> io::Result<()> {
    let fs = empty_fs()?;
    let path = fs.path();

    let base_name = "foo.txt";
    let base_path = path.join(base_name);
    File::create(&base_path)?;
    debug!("Duplicating {}", base_path.display());
    operation_copy(vec![base_path.clone()], path.to_owned())
        .await
        .expect("Copy operation should have succeeded");

    assert!(base_path.exists(), "Original file should still exist");
    let expected = path.join(format!("foo ({} 1).txt", fl!("copy_noun")));
    assert!(expected.exists(), "File should have been duplicated");

    Ok(())
}

#[test(compio::test)]
async fn copy_dir_to_same_location() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, 0, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    // First directory path
    let first_dir = filter_dirs(path)?
        .next()
        .expect("Should have at least one directory");
    let base_name = first_dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("First directory exists and has a valid name");
    debug!("Duplicating directory {}", first_dir.display());
    operation_copy(vec![first_dir.clone()], path.to_owned())
        .await
        .expect("Copy operation should have succeeded");

    assert!(first_dir.exists(), "Original directory should still exist");
    let expected = path.join(format!("{base_name} ({} 1)", fl!("copy_noun")));
    assert!(expected.exists(), "Directory should have been duplicated");

    Ok(())
}

#[test(compio::test)]
async fn copying_file_multiple_times_to_same_location() -> io::Result<()> {
    let fs = empty_fs()?;
    let path = fs.path();

    let base_name = "cosmic";
    let base_path = path.join(base_name);
    File::create(&base_path)?;

    for i in 1..5 {
        debug!("Duplicating {}", base_path.display());
        operation_copy(vec![base_path.clone()], path.to_owned())
            .await
            .expect("Copy operation should have succeeded");
        assert!(base_path.exists(), "Original file should still exist");
        assert!(
            path.join(format!("{base_name} ({} {i})", fl!("copy_noun")))
                .exists(),
            "File should have been duplicated (copy #{i})"
        );
    }

    Ok(())
}

#[test(compio::test)]
async fn copy_to_diff_dir_doesnt_dupe_files() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, NUM_HIDDEN, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    let (first_dir, second_dir) = {
        let mut dirs = filter_dirs(path)?;
        (
            dirs.next().expect("Should have at least two dirs"),
            dirs.next().expect("Should have at least two dirs"),
        )
    };
    let first_file = filter_files(&first_dir)?
        .next()
        .expect("Should have at least one file");
    // Both directories have a file with the same name.
    let base_name = first_file
        .file_name()
        .and_then(|name| name.to_str())
        .expect("File name exists and is valid");

    fs::write(&first_file, "from the first folder")?;
    fs::write(second_dir.join(base_name), "already in the second folder")?;

    debug!(
        "Copying {} to {}",
        first_file.display(),
        second_dir.display()
    );
    operation_copy(vec![first_file.clone()], second_dir.clone())
        .await
        .expect(concat!(
            "Copy operation should have been cancelled ",
            "because we're copying to different directories ",
            "without replacement"
        ));
    assert_eq!(
        fs::read_to_string(&first_file)?,
        "from the first folder",
        "First file should be unchanged"
    );
    assert_eq!(
        fs::read_to_string(second_dir.join(base_name))?,
        "already in the second folder",
        "Second file should not have been replaced"
    );

    Ok(())
}

#[test(compio::test)]
async fn copy_file_with_diff_name_to_diff_dir() -> io::Result<()> {
    let fs = empty_fs()?;
    let path = fs.path();

    let dir_path = path.join("cosmic");
    fs::create_dir(&dir_path)?;
    let file_path = path.join("ferris");
    File::create(&file_path)?;
    let expected = dir_path.join("ferris");

    debug!("Copying {} to {}", file_path.display(), expected.display());
    operation_copy(vec![file_path.clone()], dir_path.clone())
        .await
        .expect("Copy operation should have succeeded");

    assert!(file_path.exists(), "Original file should still exist");
    assert!(expected.exists(), "File should have been copied");

    Ok(())
}

#[test(compio::test)]
async fn extract_zip_with_files_and_symlink() -> Result<(), Box<dyn std::error::Error>> {
    let fs = tempdir()?;
    let archive_path = fs.path().join("archive.zip");
    let extract_dir = fs.path().join("archive");

    {
        let file = File::create(&archive_path)?;
        let mut archive = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();

        archive.add_directory("a/", options)?;
        archive.start_file("a/FileA", options)?;
        archive.write_all(b"a")?;
        archive.start_file("FileB", options)?;
        archive.write_all(b"b")?;
        archive.add_symlink("FileC", "a/FileA", options)?;
        archive.finish()?;
    }

    let (tx, _rx) = mpsc::channel(1);
    Operation::Extract {
        paths: Box::new([archive_path]),
        to: fs.path().to_path_buf(),
        password: None,
    }
    .perform(&sync::Mutex::new(tx).into(), Controller::default())
    .await?;

    assert_eq!(fs::read_to_string(extract_dir.join("a/FileA"))?, "a");
    assert_eq!(fs::read_to_string(extract_dir.join("FileB"))?, "b");

    let link = extract_dir.join("FileC");
    assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
    assert_eq!(fs::read_link(&link)?, Path::new("a/FileA"));
    assert_eq!(fs::read_to_string(&link)?, "a");

    Ok(())
}

/// Every file and folder below `root`, with the contents of the files.
fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
    walkdir::WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let contents = entry
                .file_type()
                .is_file()
                .then(|| fs::read(entry.path()).unwrap());
            let name = entry.path().strip_prefix(root).unwrap().to_path_buf();
            (name, contents)
        })
        .collect()
}

/// A folder and a file with names that are not Unicode text, as old drives hold them. The
/// long ones do not fit a TAR header, and some of them start with such a byte.
fn names_that_are_not_unicode(root: &Path) -> io::Result<Vec<PathBuf>> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let name = |start: &[u8], length: usize| {
        let mut bytes = start.to_vec();
        bytes.resize(start.len() + length, b'x');
        OsString::from_vec(bytes)
    };
    let folder = root.join(name(b"\xc9t\xe9", 0));
    let empty = folder.join(name(b"\xf1", 150));
    fs::create_dir_all(&empty)?;
    fs::write(folder.join("plain.txt"), "plain")?;
    fs::write(folder.join(name(b"caf\xe9", 0)), "short")?;
    fs::write(folder.join(name(b"\xe9", 150)), "long")?;
    let file = root.join(name(b"\xfc", 120));
    fs::write(&file, "selected")?;
    Ok(vec![folder, file])
}

#[test(compio::test)]
async fn tar_keeps_names_that_are_not_unicode() -> Result<(), Box<dyn std::error::Error>> {
    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        let fs = tempdir()?;
        let source = fs.path().join("source");
        fs::create_dir(&source)?;
        let paths = names_that_are_not_unicode(&source)?;
        let out = fs.path().join("out");
        fs::create_dir(&out)?;
        let archive = out.join(format!("names{}", archive_type.extension()));

        let (tx, _rx) = mpsc::channel(1);
        let msg_tx = std::sync::Arc::new(sync::Mutex::new(tx));
        let controller = Controller::default();
        Operation::Compress {
            paths,
            to: archive.clone(),
            archive_type,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: None,
        }
        .perform(&msg_tx, controller.clone())
        .await?;

        let expected = tree(&source);
        let progress = controller.snapshot();
        assert_eq!(progress.total_files, Some(expected.len() as u64));
        assert_eq!(progress.files_done, expected.len() as u64);

        Operation::Extract {
            paths: Box::new([archive]),
            to: out.clone(),
            password: None,
        }
        .perform(&msg_tx, Controller::default())
        .await?;
        assert_eq!(tree(&out.join("names")), expected);
    }
    Ok(())
}

#[test(compio::test)]
async fn zip_refuses_a_name_that_is_not_unicode() -> Result<(), Box<dyn std::error::Error>> {
    let fs = tempdir()?;
    let source = fs.path().join("source");
    fs::create_dir(&source)?;
    let mut paths = names_that_are_not_unicode(&source)?;
    let plain = source.join("first.txt");
    fs::write(&plain, "first")?;
    paths.insert(0, plain);
    let first = paths[1].file_name().unwrap().to_string_lossy().into_owned();
    let out = fs.path().join("out");
    fs::create_dir(&out)?;

    let (tx, _rx) = mpsc::channel(1);
    let error = Operation::Compress {
        paths,
        to: out.join("names.zip"),
        archive_type: ArchiveType::Zip,
        level: CompressionLevel::default(),
        threads: CompressionThreads::default(),
        password: None,
    }
    .perform(&sync::Mutex::new(tx).into(), Controller::default())
    .await
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        fl!("archive-zip-name", name = first.as_str())
    );
    assert_eq!(fs::read_dir(&out)?.count(), 0);
    Ok(())
}
