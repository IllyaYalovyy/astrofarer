use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use zip::write::SimpleFileOptions;

fn build_zip(
    build: impl FnOnce(&mut zip::ZipWriter<io::Cursor<Vec<u8>>>),
) -> zip::ZipArchive<io::Cursor<Vec<u8>>> {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    build(&mut writer);
    zip::ZipArchive::new(io::Cursor::new(writer.finish().unwrap().into_inner())).unwrap()
}

/// Lists names and modes of everything below `dir`, without following links.
fn snapshot(dir: &Path) -> Vec<(PathBuf, u32)> {
    let mut entries: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(|e| {
            let e = e.unwrap();
            let mode = e.path().symlink_metadata().unwrap().permissions().mode();
            (e.path().to_path_buf(), mode)
        })
        .collect();
    entries.sort();
    entries
}

/// Extracts into `root/dest` with `root/outside` (mode 0o750) next to it.
fn extract_hostile(
    archive: &mut zip::ZipArchive<io::Cursor<Vec<u8>>>,
    outside: &Path,
    dest: &Path,
) -> zip::result::ZipResult<()> {
    zip_extract(archive, dest, None, Controller::default())?;
    assert_eq!(outside.read_dir().unwrap().count(), 0);
    Ok(())
}

fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    let dest = root.path().join("dest");
    fs::create_dir(&outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o750)).unwrap();
    fs::create_dir(&dest).unwrap();
    (root, outside, dest)
}

fn assert_untouched(root: &Path, before: &[(PathBuf, u32)], outside: &Path) {
    assert_eq!(snapshot(outside), before);
    assert_eq!(
        outside.metadata().unwrap().permissions().mode() & 0o7777,
        0o750
    );
    assert_eq!(
        fs::read_dir(root).unwrap().count(),
        2,
        "nothing may appear next to the destination"
    );
}

#[test]
fn symlink_then_file_below_it_does_not_escape() {
    for target in ["{outside}", "../outside"] {
        let (root, outside, dest) = setup();
        let before = snapshot(&outside);
        let target = target.replace("{outside}", outside.to_str().unwrap());
        let mut archive = build_zip(|w| {
            let options = SimpleFileOptions::default();
            w.add_symlink("link", &target, options).unwrap();
            w.start_file("link/evil", options.unix_permissions(0o777))
                .unwrap();
            w.write_all(b"evil").unwrap();
        });
        assert!(extract_hostile(&mut archive, &outside, &dest).is_err());
        assert_untouched(root.path(), &before, &outside);
    }
}

#[test]
fn existing_symlink_in_destination_is_not_followed() {
    let (root, outside, dest) = setup();
    let before = snapshot(&outside);
    std::os::unix::fs::symlink(&outside, dest.join("link")).unwrap();
    let mut archive = build_zip(|w| {
        let options = SimpleFileOptions::default().unix_permissions(0o777);
        w.add_directory("link/", options).unwrap();
    });
    assert!(extract_hostile(&mut archive, &outside, &dest).is_err());
    assert_untouched(root.path(), &before, &outside);
}

#[test]
fn dir_entry_below_symlink_is_not_chmodded() {
    let (root, outside, dest) = setup();
    let before = snapshot(&outside);
    let mut archive = build_zip(|w| {
        let options = SimpleFileOptions::default().unix_permissions(0o777);
        w.add_symlink("link", "../outside", options).unwrap();
        w.add_directory("link/", options).unwrap();
    });
    assert!(extract_hostile(&mut archive, &outside, &dest).is_err());
    assert_untouched(root.path(), &before, &outside);
}

#[test]
fn symlink_with_parent_dir_target_nested_escape_is_rejected() {
    let (root, outside, dest) = setup();
    let before = snapshot(&outside);
    let mut archive = build_zip(|w| {
        let options = SimpleFileOptions::default();
        w.add_directory("a/", options).unwrap();
        w.add_symlink("a/link", "../../outside", options).unwrap();
    });
    assert!(extract_hostile(&mut archive, &outside, &dest).is_err());
    assert_untouched(root.path(), &before, &outside);
}

#[test]
fn entry_name_with_parent_dir_does_not_escape() {
    let (root, outside, dest) = setup();
    let before = snapshot(&outside);
    for name in ["../outside/evil", "a/../../outside/evil"] {
        let mut archive = build_zip(|w| {
            w.start_file(name, SimpleFileOptions::default()).unwrap();
            w.write_all(b"evil").unwrap();
        });
        assert!(extract_hostile(&mut archive, &outside, &dest).is_err());
        assert_untouched(root.path(), &before, &outside);
    }
}

#[test]
fn internal_relative_symlink_is_preserved() {
    let (_root, _outside, dest) = setup();
    let mut archive = build_zip(|w| {
        let options = SimpleFileOptions::default();
        w.add_directory("a/", options).unwrap();
        w.add_directory("b/", options).unwrap();
        w.start_file("a/file", options).unwrap();
        w.write_all(b"data").unwrap();
        w.add_symlink("b/link", "../a/file", options).unwrap();
    });
    zip_extract(&mut archive, &dest, None, Controller::default()).unwrap();
    let link = dest.join("b/link");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("../a/file"));
    assert_eq!(fs::read_to_string(&link).unwrap(), "data");
}

#[test]
fn oversized_symlink_target_fails_cleanly() {
    let (_root, _outside, dest) = setup();
    let target = "a".repeat(MAX_SYMLINK_TARGET_LEN as usize + 1);
    let mut archive = build_zip(|w| {
        w.add_symlink("link", &target, SimpleFileOptions::default())
            .unwrap();
    });
    assert!(zip_extract(&mut archive, &dest, None, Controller::default()).is_err());
    assert!(dest.join("link").symlink_metadata().is_err());
}

#[test]
fn system_errors_and_cancellation_are_not_blamed_on_the_archive() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    fs::write(&file, "in the way").unwrap();
    for (name, bytes) in [
        (
            "a.zip",
            &include_bytes!("../../samples/archive/fixture.zip")[..],
        ),
        (
            "a.tar.gz",
            &include_bytes!("../../samples/archive/fixture.tar.gz")[..],
        ),
    ] {
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();

        // The destination cannot be created below a file
        let out = file.join("out");
        let error = extract(&archive, &out, &file, &None, &Controller::default())
            .unwrap_err()
            .to_string();
        assert!(!error.contains("damaged"), "{name}: {error}");

        let controller = Controller::default();
        controller.cancel();
        let out = root.path().join("out");
        let error = extract(&archive, &out, root.path(), &None, &controller)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("damaged"), "{name}: {error}");
        assert!(controller.is_cancelled());
    }
}

/// A name, its data (none for a folder) and its Unix mode.
type Entry<'a> = (&'a str, Option<&'a [u8]>, Option<u32>);

fn sevenz_of(entries: &[Entry], method: sevenz_rust2::EncoderConfiguration) -> Vec<u8> {
    let mut writer = sevenz_rust2::ArchiveWriter::new(io::Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(vec![method]);
    for &(name, data, mode) in entries {
        let mut entry = match data {
            Some(_) => sevenz_rust2::ArchiveEntry::new_file(name),
            None => sevenz_rust2::ArchiveEntry::new_directory(name),
        };
        if let Some(mode) = mode {
            entry.has_windows_attributes = true;
            entry.windows_attributes = SEVENZ_UNIX_EXTENSION | (mode << 16);
        }
        writer.push_archive_entry(entry, data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn sevenz_lzma2(entries: &[Entry]) -> Vec<u8> {
    sevenz_of(entries, sevenz_rust2::EncoderMethod::LZMA2.into())
}

/// Unpacks `bytes` as a 7z archive into `dest`, as `extract` does for a file. The archive is
/// kept outside of `root`, so that nothing but the result is below it.
fn extract_7z(root: &Path, bytes: &[u8], dest: &Path) -> Result<(), OperationError> {
    extract_7z_with(root, bytes, dest, &None)
}

fn extract_7z_with(
    root: &Path,
    bytes: &[u8],
    dest: &Path,
    password: &Option<String>,
) -> Result<(), OperationError> {
    let kept = tempfile::tempdir().unwrap();
    let archive = kept.path().join("archive.7z");
    fs::write(&archive, bytes).unwrap();
    extract(&archive, dest, root, password, &Controller::default())
}

#[test]
fn fixture_7z_unpacks_to_what_it_holds() {
    let (root, _outside, dest) = setup();
    extract_7z(
        root.path(),
        include_bytes!("../../samples/archive/fixture.7z"),
        &dest,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("hello.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(dest.join("nested/data.txt")).unwrap(),
        "nested data\n"
    );
    assert!(dest.join("nested").is_dir());
    // 2026-01-02 03:04 UTC, as 7-Zip stored it
    let modified = fs::metadata(dest.join("hello.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_323_040);
    let off = modified
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    // 7-Zip stores UTC; a day covers any zone the fixture may have been made in
    assert!(off.as_secs() <= 24 * 3600, "{modified:?}");
    assert_eq!(
        walkdir::WalkDir::new(&dest)
            .min_depth(1)
            .into_iter()
            .count(),
        3
    );
}

#[test]
fn unsupported_7z_creates_nothing() {
    let (root, _outside, dest) = setup();
    let error = extract_7z(
        root.path(),
        include_bytes!("../../samples/archive/fixture-deflate64.7z"),
        &dest,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("DEFLATE64") && error.contains("cannot be read"),
        "{error}"
    );
    assert_eq!(dest.read_dir().unwrap().count(), 0);
    // The password is asked for, not blamed on the archive
    let error = extract_7z(
        root.path(),
        include_bytes!("../../samples/archive/fixture-encrypted.7z"),
        &dest,
    )
    .unwrap_err();
    assert!(
        matches!(error.kind, OperationErrorType::PasswordRequired),
        "{error:?}"
    );
    let right = Some("password".to_owned());
    let encrypted = include_bytes!("../../samples/archive/fixture-encrypted.7z");
    extract_7z_with(root.path(), encrypted, &dest, &right).unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("hello.txt")).unwrap(),
        "hello\n"
    );
}

#[test]
fn damaged_7z_is_reported_when_unpacking() {
    let (root, _outside, dest) = setup();
    let bytes = include_bytes!("../../samples/archive/fixture.7z");
    let mut damaged = bytes.to_vec();
    damaged[33] ^= 0xff;
    let error = extract_7z(root.path(), &damaged, &dest)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is damaged or is not a valid 7z"), "{error}");
    let error = extract_7z(root.path(), &bytes[..bytes.len() - 10], &dest)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is damaged or is not a valid 7z"), "{error}");
}

#[test]
fn hostile_7z_does_not_escape() {
    for names in [
        vec!["../outside/evil"],
        vec!["/abs/evil"],
        vec!["dir/../../outside/evil"],
    ] {
        let (root, outside, dest) = setup();
        let before = snapshot(&outside);
        let entries: Vec<_> = names
            .iter()
            .map(|name| (*name, Some(&b"evil"[..]), None))
            .collect();
        let error = extract_7z(root.path(), &sevenz_lzma2(&entries), &dest).unwrap_err();
        assert!(
            error.to_string().contains("damaged or is not"),
            "{names:?}: {error}"
        );
        assert_untouched(root.path(), &before, &outside);
        assert!(!Path::new("/abs/evil").exists());
    }
}

#[test]
fn symlinks_in_7z_stay_inside() {
    let (root, outside, dest) = setup();
    let before = snapshot(&outside);
    let link = |name, target: &'static [u8]| (name, Some(target), Some(0o120777));
    // A link that leads out, and a file written below it
    for entries in [
        vec![link("link", b"../outside")],
        vec![link("link", b"/etc")],
        vec![link("link", b"."), ("link/evil", Some(&b"evil"[..]), None)],
    ] {
        let _ = extract_7z(root.path(), &sevenz_lzma2(&entries), &dest);
        assert_eq!(snapshot(&outside), before);
        assert!(!Path::new("/etc/evil").exists());
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
    }
    // One that stays is kept
    let entries = [
        ("a", None, None),
        ("a/file", Some(&b"data"[..]), None),
        ("a/link", Some(&b"file"[..]), Some(0o120777)),
    ];
    extract_7z(root.path(), &sevenz_lzma2(&entries), &dest).unwrap();
    let link = dest.join("a/link");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("file"));
    let target = "a".repeat(MAX_SYMLINK_TARGET_LEN as usize + 1);
    let entries = [("long", Some(target.as_bytes()), Some(0o120777))];
    fs::remove_dir_all(&dest).unwrap();
    fs::create_dir(&dest).unwrap();
    assert!(extract_7z(root.path(), &sevenz_lzma2(&entries), &dest).is_err());
    assert!(dest.join("long").symlink_metadata().is_err());
}

#[test]
fn modes_of_7z_entries_are_kept_without_setuid() {
    let (root, _outside, dest) = setup();
    let entries = [
        ("tree", None, Some(0o40500)),
        ("tree/run", Some(&b"#!/bin/sh\n"[..]), Some(0o104755)),
        ("tree/plain", Some(&b"x"[..]), Some(0o100640)),
        ("tree/none", Some(&b"x"[..]), None),
    ];
    extract_7z(root.path(), &sevenz_lzma2(&entries), &dest).unwrap();
    let mode = |name: &str| fs::metadata(dest.join(name)).unwrap().permissions().mode();
    assert_eq!(mode("tree/run") & 0o7777, 0o755);
    assert_eq!(mode("tree/plain") & 0o7777, 0o640);
    // The folder became read-only only after what is in it was written
    assert_eq!(mode("tree") & 0o7777, 0o500);
    // Let the temporary folder be removed
    fs::set_permissions(dest.join("tree"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn cancelled_7z_unpack_reports_the_stop() {
    let (root, _outside, dest) = setup();
    let archive = root.path().join("archive.7z");
    fs::write(&archive, include_bytes!("../../samples/archive/fixture.7z")).unwrap();
    let controller = Controller::default();
    controller.cancel();
    let error = extract(&archive, &dest, root.path(), &None, &controller)
        .unwrap_err()
        .to_string();
    assert!(!error.contains("damaged"), "{error}");
    assert!(controller.is_cancelled());
}

/// Cancels the operation when the bytes `marker` are read while `armed`.
struct CancelAt {
    zip: io::Cursor<Vec<u8>>,
    marker: &'static [u8],
    // Opening an archive reads around in it
    armed: Arc<AtomicBool>,
    controller: Controller,
}

impl Read for CancelAt {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.zip.read(buf)?;
        if self.armed.load(Ordering::Relaxed)
            && buf[..count]
                .windows(self.marker.len())
                .any(|w| w == self.marker)
        {
            self.controller.cancel();
        }
        Ok(count)
    }
}

impl io::Seek for CancelAt {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.zip.seek(pos)
    }
}

#[test]
fn zip_cancelled_part_way_publishes_nothing() {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    // A read-only folder must not keep the unfinished extraction from being removed
    writer
        .add_directory("locked/", stored.unix_permissions(0o555))
        .unwrap();
    for (name, data) in [("locked/one", "first file"), ("two", "second file")] {
        writer.start_file(name, stored).unwrap();
        writer.write_all(data.as_bytes()).unwrap();
    }
    let controller = Controller::default();
    let armed = Arc::new(AtomicBool::new(false));
    let mut archive = zip::ZipArchive::new(CancelAt {
        zip: writer.finish().unwrap(),
        marker: b"second file",
        armed: armed.clone(),
        controller: controller.clone(),
    })
    .unwrap();
    armed.store(true, Ordering::Relaxed);
    let root = tempfile::tempdir().unwrap();

    crate::operation::extraction::into_new_folder(root.path(), "out", &controller, |dir| {
        let result = zip_extract(&mut archive, dir, None, controller.clone());
        assert_eq!(fs::read(dir.join("locked/one")).unwrap(), b"first file");
        result.map_err(|e| OperationError::from_err(e, &controller))
    })
    .unwrap_err();

    assert!(controller.is_cancelled());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn symlink_with_lying_declared_size_fails_cleanly() {
    let (_root, _outside, dest) = setup();
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.add_symlink("link", "target1", options).unwrap();
    let mut bytes = writer.finish().unwrap().into_inner();
    // Patch the declared uncompressed size in the central directory
    let central = bytes
        .windows(4)
        .position(|w| w == [0x50, 0x4b, 0x01, 0x02])
        .unwrap();
    bytes[central + 24..central + 28].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap();
    assert!(zip_extract(&mut archive, &dest, None, Controller::default()).is_err());
    assert!(dest.join("link").symlink_metadata().is_err());
}
