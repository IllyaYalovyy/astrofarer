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

use super::reader::throttle::Throttle;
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
    let destination_entries = fs::read_dir(&second_dir)?.count();

    debug!(
        "Copying {} to {}",
        first_file.display(),
        second_dir.display()
    );
    let error = operation_copy(vec![first_file.clone()], second_dir.clone())
        .await
        .expect_err(concat!(
            "Copy operation should have been cancelled ",
            "because we're copying to different directories ",
            "without replacement"
        ));
    assert_eq!(error.to_string(), fl!("cancelled"));
    assert!(error.selection.as_ref().unwrap().changed.is_empty());
    assert_eq!(fs::read_dir(&second_dir)?.count(), destination_entries);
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
        progress: Default::default(),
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
            progress: Default::default(),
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

/// The result of `work`, which fails the test if it takes over ten seconds. The clock is a thread
/// because the async runtime has no timer in every build.
async fn comes_to_an_end<T>(work: impl std::future::Future<Output = T>) -> T {
    let (tx, late) = cosmic::iced::futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let _ = tx.send(());
    });
    match future::select(std::pin::pin!(work), late).await {
        future::Either::Left((result, _)) => result,
        future::Either::Right(_) => panic!("the work did not come to an end"),
    }
}

/// A folder `settings` with a plain file and, under the given names, a named pipe (`pipe`), a
/// socket (`socket`), a link to a pipe beside the folder (`pipe-link`) and a link to a device
/// (`device-link`). Returns the folder and the sockets, which must outlive the test.
fn folder_with_special_files(
    root: &Path,
    names: &[&str],
) -> io::Result<(PathBuf, Vec<std::os::unix::net::UnixListener>)> {
    let make_pipe = |path: &Path| {
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
        // SAFETY: `c_path` is a valid NUL-terminated string.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let folder = root.join("settings");
    fs::create_dir(&folder)?;
    fs::write(folder.join("plain.txt"), "plain")?;
    let mut sockets = Vec::new();
    for name in names {
        let path = folder.join(name);
        match *name {
            "pipe" => make_pipe(&path)?,
            "socket" => sockets.push(std::os::unix::net::UnixListener::bind(&path)?),
            "pipe-link" => {
                make_pipe(&root.join("outside-pipe"))?;
                std::os::unix::fs::symlink("../outside-pipe", &path)?;
            }
            "device-link" => std::os::unix::fs::symlink("/dev/null", &path)?,
            _ => unreachable!(),
        }
    }
    Ok((folder, sockets))
}

#[test(compio::test)]
async fn zip_refuses_named_pipes_and_leaves_nothing() -> Result<(), Box<dyn std::error::Error>> {
    // Each folder holds one special item, so the item named does not depend on the drive's
    // listing order.
    for name in ["pipe", "pipe-link"] {
        let fs = tempdir()?;
        let (folder, _sockets) = folder_with_special_files(fs.path(), &[name])?;
        let out = fs.path().join("out");
        fs::create_dir(&out)?;

        let (tx, _rx) = mpsc::channel(1);
        let msg_tx = std::sync::Arc::new(sync::Mutex::new(tx));
        let compress = Operation::Compress {
            paths: vec![folder],
            to: out.join("settings.zip"),
            archive_type: ArchiveType::Zip,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: None,
        }
        .perform(&msg_tx, Controller::default());
        let error = comes_to_an_end(compress).await.unwrap_err().to_string();

        let item = format!("settings/{name}");
        let expected = fl!("archive-zip-pipe", name = item.as_str());
        assert_eq!(error, expected, "{name}");
        assert_eq!(fs::read_dir(&out)?.count(), 0, "{name}");
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_leaves_sockets_and_devices_out_and_names_them()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::{fs::symlink, net::UnixListener};

    for archive_type in [ArchiveType::Zip, ArchiveType::Tgz, ArchiveType::TarZst] {
        let fs = tempdir()?;
        let root = fs.path();
        let (folder, _sockets) = folder_with_special_files(root, &["socket", "device-link"])?;
        fs::create_dir_all(folder.join("keys/agent"))?;
        fs::write(folder.join("keys/agent/key"), "key")?;
        let _deep = UnixListener::bind(folder.join("keys/agent/deep"))?;
        symlink("../socket", folder.join("keys/socket-link"))?;
        let selected_socket = root.join("selected");
        let _selected = UnixListener::bind(&selected_socket)?;
        let archive = root.join(format!("backup{}", archive_type.extension()));

        // As in search results, an item inside a selected folder is selected too
        let paths = vec![
            folder.clone(),
            selected_socket.clone(),
            folder.join("socket"),
        ];
        let done = compress(paths.clone(), &archive, archive_type, None).await?;

        let not_archived = [
            selected_socket,
            folder.join("device-link"),
            folder.join("keys/agent/deep"),
            folder.join("keys/socket-link"),
            folder.join("socket"),
        ];
        assert_eq!(done.not_archived, not_archived, "{archive_type:?}");
        let operation = Operation::Compress {
            paths,
            to: archive.clone(),
            archive_type,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: None,
        };
        let plain = |text: String| text.replace(['\u{2068}', '\u{2069}'], "");
        let start = format!(
            "Compressed 1 item from \"unknown folder\" to \"backup{}\". Left out, because an archive \
             cannot hold sockets, devices or links to them: ",
            archive_type.extension()
        );
        assert_eq!(
            plain(operation.completed_text(&done)),
            start.clone()
                + "\"selected\", \"settings/device-link\", \"settings/keys/agent/deep\", \
                   \"settings/keys/socket-link\", \"settings/socket\""
        );
        assert_eq!(
            plain(operation.toast(&done).unwrap()),
            start
                + "\"selected\", \"settings/device-link\", \"settings/keys/agent/deep\" and 2 more"
        );

        let extracted = test_and_extract(&archive).await?;
        let expected = [
            ("settings", None),
            ("settings/keys", None),
            ("settings/keys/agent", None),
            ("settings/keys/agent/key", Some("key")),
            ("settings/plain.txt", Some("plain")),
        ]
        .map(|(name, text)| {
            (
                PathBuf::from(name),
                text.map(|text| text.as_bytes().to_vec()),
            )
        });
        assert_eq!(tree(&extracted), expected.into(), "{archive_type:?}");
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_only_sockets_and_devices_creates_nothing()
-> Result<(), Box<dyn std::error::Error>> {
    for archive_type in [ArchiveType::Zip, ArchiveType::Tgz, ArchiveType::TarZst] {
        let fs = tempdir()?;
        let (folder, _sockets) = folder_with_special_files(fs.path(), &["socket", "device-link"])?;
        let out = fs.path().join("out");
        fs::create_dir(&out)?;

        let error = compress(
            vec![folder.join("socket"), folder.join("device-link")],
            &out.join("settings.archive"),
            archive_type,
            None,
        )
        .await
        .unwrap_err();

        let names = "\"device-link\", \"socket\"";
        assert_eq!(
            error.to_string(),
            fl!("archive-only-special", names = names),
            "{archive_type:?}"
        );
        assert_eq!(fs::read_dir(&out)?.count(), 0, "{archive_type:?}");
    }
    Ok(())
}

#[test(compio::test)]
async fn tar_keeps_a_named_pipe() -> Result<(), Box<dyn std::error::Error>> {
    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        let fs = tempdir()?;
        let (folder, _sockets) = folder_with_special_files(fs.path(), &["pipe", "pipe-link"])?;
        let archive = fs
            .path()
            .join(format!("settings{}", archive_type.extension()));

        let (tx, _rx) = mpsc::channel(1);
        let msg_tx = std::sync::Arc::new(sync::Mutex::new(tx));
        let compress = Operation::Compress {
            paths: vec![folder],
            to: archive.clone(),
            archive_type,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: None,
        }
        .perform(&msg_tx, Controller::default());
        comes_to_an_end(compress).await?;

        let reader: Box<dyn io::Read> = match archive_type {
            ArchiveType::Tgz => Box::new(flate2::read::GzDecoder::new(File::open(&archive)?)),
            _ => Box::new(zstd::stream::read::Decoder::new(File::open(&archive)?)?),
        };
        let mut kinds = tar::Archive::new(reader)
            .entries()?
            .map(|entry| {
                let entry = entry?;
                Ok((
                    entry.path()?.to_string_lossy().into_owned(),
                    entry.header().entry_type().is_fifo(),
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        kinds.sort();
        assert_eq!(
            kinds,
            [
                ("settings".to_string(), false),
                ("settings/pipe".to_string(), true),
                ("settings/pipe-link".to_string(), true),
                ("settings/plain.txt".to_string(), false),
            ]
        );
        // Beside the folder, the pipe it links to and the archive: no staging file
        assert_eq!(fs::read_dir(fs.path())?.count(), 3);
    }
    Ok(())
}

async fn compress(
    paths: Vec<PathBuf>,
    to: &Path,
    archive_type: ArchiveType,
    password: Option<&str>,
) -> Result<OperationSelection, OperationError> {
    let (tx, _rx) = mpsc::channel(1);
    let msg_tx = std::sync::Arc::new(sync::Mutex::new(tx));
    let work = Operation::Compress {
        paths,
        to: to.to_path_buf(),
        archive_type,
        level: CompressionLevel::default(),
        threads: CompressionThreads::default(),
        password: password.map(|text| super::Password(text.into())),
    }
    .perform(&msg_tx, Controller::default());
    comes_to_an_end(work).await
}

/// Where the links to folders below `root` lead, as written in them.
fn links(root: &Path) -> std::collections::BTreeMap<String, String> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path_is_symlink())
        .map(|entry| {
            let name = entry.path().strip_prefix(root).unwrap();
            let target = fs::read_link(entry.path()).unwrap();
            (name.display().to_string(), target.display().to_string())
        })
        .collect()
}

#[test(compio::test)]
async fn compressing_keeps_linked_folders() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;

    for (archive_type, password) in [
        (ArchiveType::Zip, None),
        (ArchiveType::Zip, Some("secret")),
        (ArchiveType::Tgz, None),
        (ArchiveType::TarZst, None),
    ] {
        let fs = tempdir()?;
        let root = fs.path();
        let long = "long-".repeat(30);
        for folder in [
            "project/lib/deep",
            &format!("project/{long}"),
            "project/sub",
            "second",
            "outside/inner",
        ] {
            fs::create_dir_all(root.join(folder))?;
        }
        fs::write(root.join("project/lib/deep/code"), "code")?;
        fs::write(root.join("second/other"), "other")?;
        fs::write(root.join("outside/inner/shared"), "shared")?;

        symlink("../lib", root.join("project/sub/sibling"))?;
        symlink(
            root.join("project/lib/deep"),
            root.join("project/sub/absolute"),
        )?;
        symlink(".", root.join("project/sub/own-parent"))?;
        symlink("../..", root.join("project/lib/deep/above"))?;
        symlink(&long, root.join("project/long-link"))?;
        symlink("../second", root.join("project/other-root"))?;
        symlink("lib/deep/code", root.join("project/file-link"))?;
        symlink("../../outside", root.join("project/sub/outside"))?;
        symlink("../../outside", root.join("outside/inner/itself"))?;

        let archive = root.join(format!("backup{}", archive_type.extension()));
        let selected = vec![root.join("project"), root.join("second")];
        compress(selected, &archive, archive_type, password).await?;

        // What is extracted must not lean on the originals
        for folder in ["project", "second", "outside"] {
            fs::remove_dir_all(root.join(folder))?;
        }
        let (tx, _rx) = mpsc::channel(1);
        Operation::Extract {
            paths: Box::new([archive]),
            to: root.to_path_buf(),
            password: password.map(|text| super::Password(text.into())),
            progress: Default::default(),
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await?;

        let out = root.join("backup");
        let expected = [
            ("project/lib/deep/above", "../.."),
            ("project/long-link", long.as_str()),
            ("project/other-root", "../second"),
            ("project/sub/absolute", "../lib/deep"),
            ("project/sub/outside/inner/itself", ".."),
            ("project/sub/own-parent", "."),
            ("project/sub/sibling", "../lib"),
        ];
        assert_eq!(
            links(&out),
            expected
                .map(|(name, target)| (name.to_string(), target.to_string()))
                .into(),
            "{archive_type:?}"
        );
        for (name, contents) in [
            ("project/sub/sibling/deep/code", "code"),
            ("project/sub/absolute/code", "code"),
            ("project/file-link", "code"),
            ("project/other-root/other", "other"),
            ("project/sub/outside/inner/shared", "shared"),
        ] {
            assert_eq!(fs::read_to_string(out.join(name))?, contents, "{name}");
        }
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_refuses_a_link_it_cannot_store() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;

    for archive_type in [ArchiveType::Zip, ArchiveType::Tgz, ArchiveType::TarZst] {
        // The last one is met in a folder outside the selection
        for (link, target, name) in [
            ("home/project/sub/up", "../..", "project/sub/up"),
            ("home/project/sub/gone", "missing", "project/sub/gone"),
            ("shared/lib/up", "..", "project/lib/up"),
        ] {
            let fs = tempdir()?;
            let root = fs.path().canonicalize()?;
            fs::create_dir_all(root.join("home/project/sub"))?;
            fs::create_dir_all(root.join("shared/lib"))?;
            symlink("../../shared/lib", root.join("home/project/lib"))?;
            symlink(target, root.join(link))?;
            let out = root.join("out");
            fs::create_dir(&out)?;

            let to = out.join(format!("project{}", archive_type.extension()));
            let error = compress(vec![root.join("home/project")], &to, archive_type, None)
                .await
                .unwrap_err()
                .to_string();

            let expected = if target == "missing" {
                fl!("archive-link-broken", name = name, target = target)
            } else {
                let above = root.join(link.split('/').next().unwrap());
                let above = above.to_string_lossy();
                fl!("archive-link-above", name = name, target = above.as_ref())
            };
            assert_eq!(error, expected, "{archive_type:?}");
            assert_eq!(fs::read_dir(&out)?.count(), 0, "{archive_type:?} {link}");
        }
    }
    Ok(())
}

/// Two links to outside folders, one inside the other, are stored in whatever order they are met.
#[test(compio::test)]
async fn compressing_stores_overlapping_outside_folders() -> Result<(), Box<dyn std::error::Error>>
{
    let fs = tempdir()?;
    let root = fs.path();
    fs::create_dir_all(root.join("shared/lib"))?;
    fs::write(root.join("shared/lib/code"), "code")?;
    let (first, second) = (root.join("first"), root.join("second"));
    for (folder, target) in [(&first, "../shared/lib"), (&second, "../shared")] {
        fs::create_dir(folder)?;
        std::os::unix::fs::symlink(target, folder.join("link"))?;
    }
    for (name, selected) in [
        ("inner-first", vec![first.clone(), second.clone()]),
        ("outer-first", vec![second, first]),
    ] {
        let archive = root.join(format!("{name}.tgz"));
        compress(selected, &archive, ArchiveType::Tgz, None).await?;
        let (tx, _rx) = mpsc::channel(1);
        Operation::Extract {
            paths: Box::new([archive]),
            to: root.to_path_buf(),
            password: None,
            progress: Default::default(),
        }
        .perform(&sync::Mutex::new(tx).into(), Controller::default())
        .await?;
        for file in ["first/link/code", "second/link/lib/code"] {
            let file = root.join(name).join(file);
            assert_eq!(fs::read_to_string(&file)?, "code", "{}", file.display());
        }
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_names_what_cannot_be_read_behind_a_link()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    for archive_type in [ArchiveType::Zip, ArchiveType::Tgz, ArchiveType::TarZst] {
        // A file in the linked folder, a folder in it that cannot be listed, one whose items
        // cannot be examined, and a link straight to a file
        for (locked, mode, link_to, name) in [
            ("team/item", 0o000, "../team", "project/link/item"),
            ("team/folder", 0o000, "../team", "project/link/folder"),
            ("team/folder", 0o400, "../team", "project/link/folder/file"),
            ("team/item", 0o000, "../team/item", "project/link"),
        ] {
            let fs = tempdir()?;
            let root = fs.path();
            fs::create_dir_all(root.join("team/folder"))?;
            fs::write(root.join("team/folder/file"), "file")?;
            fs::write(root.join("team/item"), "item")?;
            fs::create_dir(root.join("project"))?;
            symlink(link_to, root.join("project/link"))?;
            let out = root.join("out");
            fs::create_dir(&out)?;
            let locked = root.join(locked);
            fs::set_permissions(&locked, fs::Permissions::from_mode(mode))?;

            let to = out.join(format!("project{}", archive_type.extension()));
            let result = compress(vec![root.join("project")], &to, archive_type, None).await;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700))?;

            let denied = io::Error::from_raw_os_error(libc::EACCES).to_string();
            assert_eq!(
                result.unwrap_err().to_string(),
                fl!("archive-read-failed", name = name, error = denied),
                "{archive_type:?}"
            );
            assert_eq!(fs::read_dir(&out)?.count(), 0, "{archive_type:?} {name}");
        }
    }
    Ok(())
}

/// Compresses `folder`, and runs `change` once the entry of `file` in it is about to be written:
/// its length is settled then, and nothing of it was read.
async fn compress_while_changing(
    folder: &Path,
    file: &Path,
    to: &Path,
    archive_type: ArchiveType,
    change: impl FnOnce() + Send,
) -> Result<OperationSelection, OperationError> {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let held = Throttle::holding(file, 0);
    let reached = held.checkpoints();
    let (compressed, ()) = std::thread::scope(|scope| {
        let changer = scope.spawn(move || {
            let started = Instant::now();
            while reached.load(Ordering::SeqCst) == 0 {
                assert!(started.elapsed() < Duration::from_secs(30), "stuck");
                std::thread::sleep(Duration::from_millis(1));
            }
            change();
            drop(held);
        });
        let compressed = compio::runtime::Runtime::new().unwrap().block_on(compress(
            vec![folder.to_path_buf()],
            to,
            archive_type,
            None,
        ));
        (compressed, changer.join().unwrap())
    });
    compressed
}

/// Tests and extracts `archive`, and returns the folder with its contents.
async fn test_and_extract(archive: &Path) -> Result<PathBuf, OperationError> {
    crate::archive::verify(archive, &None, &Controller::default())?;
    let out = archive.with_file_name("out");
    fs::create_dir(&out).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let extracted = Operation::Extract {
        paths: Box::new([archive.to_path_buf()]),
        to: out,
        password: None,
        progress: Default::default(),
    }
    .perform(&sync::Mutex::new(tx).into(), Controller::default())
    .await?;
    Ok(extracted.selected[0].clone())
}

/// Data that is no zeros and has no period of a block.
fn content(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 + 1).collect()
}

/// Writes 4096 bytes at each of `offsets` of a new file of `len` bytes, leaving holes between.
fn write_with_holes(path: &Path, offsets: impl IntoIterator<Item = u64>, len: u64) {
    use std::os::unix::fs::FileExt;

    let file = File::create(path).unwrap();
    file.set_len(len).unwrap();
    for offset in offsets {
        file.write_all_at(&content(4096), offset).unwrap();
    }
}

#[test(compio::test)]
async fn compressing_a_growing_file_keeps_the_archive_intact()
-> Result<(), Box<dyn std::error::Error>> {
    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        for holes in [false, true] {
            let tmp = tempdir()?;
            let folder = tmp.path().join("project");
            fs::create_dir(&folder)?;
            for i in 0..10 {
                fs::write(folder.join(format!("other-{i}")), content(1000 * i))?;
            }
            let growing = folder.join("growing.log");
            if holes {
                write_with_holes(&growing, [0, 1 << 18], (1 << 19) + 100);
            } else {
                fs::write(&growing, content(100_100))?;
            }
            let before = fs::read(&growing)?;

            let archive = tmp.path().join(format!("a{}", archive_type.extension()));
            compress_while_changing(&folder, &growing, &archive, archive_type, || {
                let mut log = File::options().append(true).open(&growing).unwrap();
                log.write_all(&content(50_000)).unwrap();
            })
            .await?;
            assert_eq!(fs::read(&growing)?.len(), before.len() + 50_000);

            let extracted = test_and_extract(&archive).await?.join("project");
            assert_eq!(fs::read_dir(&extracted)?.count(), 11);
            for i in 0..10 {
                let other = fs::read(extracted.join(format!("other-{i}")))?;
                assert!(other == content(1000 * i), "{archive_type:?} {i}");
            }
            let stored = fs::read(extracted.join("growing.log"))?;
            assert!(stored == before, "{archive_type:?} holes: {holes}");
        }
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_names_a_file_that_becomes_shorter() -> Result<(), Box<dyn std::error::Error>> {
    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        // Cut off in its data, to nothing, and in the hole at its end
        for (holes, left) in [(false, 60_000), (false, 0), (true, 1 << 18)] {
            let tmp = tempdir()?;
            let folder = tmp.path().join("project");
            fs::create_dir(&folder)?;
            fs::write(folder.join("other"), "other")?;
            let shrinking = folder.join("state.db");
            if holes {
                write_with_holes(&shrinking, [0], 1 << 19);
            } else {
                fs::write(&shrinking, content(100_100))?;
            }

            let archive = tmp.path().join(format!("a{}", archive_type.extension()));
            let error =
                compress_while_changing(&folder, &shrinking, &archive, archive_type, || {
                    let file = File::options().write(true).open(&shrinking).unwrap();
                    file.set_len(left).unwrap();
                })
                .await
                .unwrap_err();

            assert_eq!(
                error.to_string(),
                fl!("archive-file-cut-short", name = "project/state.db"),
                "{archive_type:?} {left}"
            );
            // Neither the archive nor its staging file
            assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
        }
    }
    Ok(())
}

#[test(compio::test)]
async fn compressing_keeps_files_with_holes() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;

    const STEP: u64 = 1 << 17;
    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        let tmp = tempdir()?;
        let folder = tmp.path().join("project");
        fs::create_dir(&folder)?;
        // The TAR header lists 4 pieces of data and each block after it 21 more
        for (name, pieces, len) in [
            ("only-a-hole", 0, STEP),
            ("hole-at-the-end", 2, 9 * STEP + 7),
            ("data-at-the-end", 3, 5 * STEP + 4096),
            ("many-pieces", 60, 200 * STEP),
        ] {
            let offsets = (0..pieces).map(|i| (2 * i + 1) * STEP);
            write_with_holes(&folder.join(name), offsets, len);
        }

        let archive = tmp.path().join(format!("a{}", archive_type.extension()));
        compress(vec![folder.clone()], &archive, archive_type, None).await?;

        let extracted = test_and_extract(&archive).await?.join("project");
        for entry in fs::read_dir(&folder)? {
            let (source, name) = (entry.as_ref().unwrap().path(), entry?.file_name());
            let copy = extracted.join(&name);
            assert!(fs::read(&copy)? == fs::read(&source)?, "{name:?}");
            let holes = |path: &Path| fs::metadata(path).map(|m| m.blocks() * 512 < m.len());
            assert_eq!(holes(&copy)?, holes(&source)?, "{name:?}");
        }
    }
    Ok(())
}

/// The kernel offers its build notes as a file with a size and contents but no allocated blocks,
/// as some drives do for ordinary files.
#[test(compio::test)]
async fn compressing_keeps_the_data_of_a_file_without_blocks()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::MetadataExt;

    let notes = Path::new("/sys/kernel/notes");
    let Ok(data) = fs::read(notes) else {
        eprintln!("not tested: {} cannot be read here", notes.display());
        return Ok(());
    };
    let stat = fs::metadata(notes)?;
    assert_eq!((stat.blocks(), stat.len()), (0, data.len() as u64));
    assert!(data.iter().any(|&byte| byte != 0));

    for archive_type in [ArchiveType::Tgz, ArchiveType::TarZst] {
        let tmp = tempdir()?;
        let folder = tmp.path().join("project");
        fs::create_dir(&folder)?;
        std::os::unix::fs::symlink(notes, folder.join("notes"))?;

        let archive = tmp.path().join(format!("a{}", archive_type.extension()));
        compress(vec![folder], &archive, archive_type, None).await?;

        let extracted = test_and_extract(&archive).await?;
        assert_eq!(fs::read(extracted.join("project/notes"))?, data);
    }
    Ok(())
}

/// The claim of verification for each outcome: files verified, files left out, and whether a move
/// renamed something.
#[test]
fn verification_is_claimed_only_for_compared_files() {
    let operation = |moving, verify| {
        let paths = ["a", "b", "c"].map(|name| Path::new("/Camera").join(name));
        let (paths, to) = (paths.to_vec(), PathBuf::from("/Backup"));
        if moving {
            Operation::Move {
                paths,
                to,
                cross_device_copy: false,
                verify,
            }
        } else {
            Operation::Copy { paths, to, verify }
        }
    };
    let (copy, cut) = (false, true);
    for (moving, verified, left_out, moved_in_place, expected) in [
        (copy, 3, 0, false, Some("Copied and verified 3 items from")),
        (cut, 3, 0, false, Some("Moved and verified 3 items from")),
        (copy, 0, 0, false, None),
        (cut, 0, 0, true, None),
        (cut, 0, 1, true, None),
        (cut, 2, 0, true, Some("Moved 3 items from")),
        (copy, 2, 1, false, Some("Finished copying from")),
        (cut, 2, 1, false, Some("Finished moving from")),
        (cut, 2, 1, true, Some("Finished moving from")),
        (copy, 0, 3, false, Some("Finished copying from")),
        (cut, 0, 3, false, Some("Finished moving from")),
    ] {
        let done = OperationSelection {
            verified,
            left_out,
            moved_in_place,
            ..Default::default()
        };
        let rest = match (moved_in_place, left_out, moving) {
            (true, 0, _) => format!(": {verified} files verified, the rest moved without copying"),
            (_, 0, _) => String::new(),
            (.., left) => {
                let (files, verb) = (
                    if left_out == 1 { "file" } else { "files" },
                    if left { "moved" } else { "copied" },
                );
                format!(": {verified} files verified, {left_out} {files} not {verb}")
            }
        };
        let expected = expected.map(|start| format!("{start} \"Camera\" to \"Backup\"{rest}"));
        let text = operation(moving, true).verified_text(&done);
        let text = text.map(|text| text.replace(['\u{2068}', '\u{2069}'], ""));
        assert_eq!(text, expected, "{done:?}");
        assert_eq!(operation(moving, false).verified_text(&done), None);
    }
}
