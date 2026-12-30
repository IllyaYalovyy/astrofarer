use super::*;
use crate::operation::destination::fault::Disconnect;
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
        #[cfg(target_os = "linux")]
        if name == "a.tar.gz" {
            assert!(error.contains("Saving"), "{name}: {error}");
            assert!(error.contains(&*file.to_string_lossy()), "{name}: {error}");
            assert!(error.contains("Not a directory"), "{name}: {error}");
        }
        assert_eq!(fs::read(&archive).unwrap(), bytes);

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

/// A ZIP of folders (names ending in `/`) and files that stores exactly these Unix modes. The
/// writer keeps only the access bits, so the others are set in the central directory.
fn zip_with_modes(entries: &[(&str, u32)]) -> zip::ZipArchive<io::Cursor<Vec<u8>>> {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for &(name, _) in entries {
        let options = SimpleFileOptions::default();
        if name.ends_with('/') {
            writer.add_directory(name, options).unwrap();
        } else {
            writer.start_file(name, options).unwrap();
            writer.write_all(b"data").unwrap();
        }
    }
    let mut bytes = writer.finish().unwrap().into_inner();
    let mut at = 0;
    for &(name, mode) in entries {
        at += bytes[at..]
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        // The upper half of the external attributes, at offset 38, holds the Unix mode
        assert_eq!(&bytes[at + 46..at + 46 + name.len()], name.as_bytes());
        bytes[at + 40..at + 42].copy_from_slice(&u16::try_from(mode).unwrap().to_le_bytes());
        // Made on Unix, without which the upper half is not read as a mode
        assert_eq!(bytes[at + 5], 3, "{name}");
        let stored = u32::from_le_bytes(bytes[at + 38..at + 42].try_into().unwrap());
        assert_eq!(stored >> 16, mode, "{name}");
        at += 46;
    }
    zip::ZipArchive::new(io::Cursor::new(bytes)).unwrap()
}

#[test]
fn modes_of_zip_entries_are_kept_without_setuid() {
    let (_root, _outside, dest) = setup();
    let mut archive = zip_with_modes(&[
        ("tree/", 0o40500),
        ("tree/setuid", 0o104755),
        ("tree/setgid", 0o102755),
        ("tree/plain", 0o100640),
        ("shared/", 0o42755),
    ]);
    zip_extract(&mut archive, &dest, None, Controller::default()).unwrap();
    let mode = |name: &str| fs::metadata(dest.join(name)).unwrap().permissions().mode();
    assert_eq!(mode("tree/setuid") & 0o7777, 0o755);
    assert_eq!(mode("tree/setgid") & 0o7777, 0o755);
    assert_eq!(mode("tree/plain") & 0o7777, 0o640);
    assert_eq!(mode("shared") & 0o7777, 0o755);
    // The folder became read-only only after what is in it was written
    assert_eq!(mode("tree") & 0o7777, 0o500);
    // Let the temporary folder be removed
    fs::set_permissions(dest.join("tree"), fs::Permissions::from_mode(0o700)).unwrap();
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
    extract(&archive, dest, root, password, &Controller::default()).map(drop)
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

/// A 7z archive of `entries` whose data is encrypted with `password`, and whose headers are too
/// if `headers`.
fn sevenz_encrypted(entries: &[Entry], password: &str, headers: bool) -> Vec<u8> {
    use sevenz_rust2::encoder_options::AesEncoderOptions;
    let mut writer = sevenz_rust2::ArchiveWriter::new(io::Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(vec![
        AesEncoderOptions::new(Password::new(password)).into(),
        sevenz_rust2::EncoderMethod::LZMA2.into(),
    ]);
    writer.set_encrypt_header(headers);
    for &(name, data, _) in entries {
        let entry = sevenz_rust2::ArchiveEntry::new_file(name);
        writer.push_archive_entry(entry, data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Extracts and tests `bytes` as 7z archives, and gives the two failures.
fn fail_7z(
    bytes: &[u8],
    password: Option<&str>,
    dest: &Path,
    root: &Path,
) -> (OperationError, OperationError) {
    let password = password.map(str::to_owned);
    let extracted = extract_7z_with(root, bytes, dest, &password).unwrap_err();
    let kept = tempfile::tempdir().unwrap();
    let archive = kept.path().join("archive.7z");
    fs::write(&archive, bytes).unwrap();
    let tested = verify(&archive, &password, &Controller::default()).unwrap_err();
    (extracted, tested)
}

fn asks_for_password(error: &OperationError) -> bool {
    matches!(error.kind, OperationErrorType::PasswordRequired)
}

#[test]
fn encrypted_7z_that_cannot_be_written_is_not_a_password_question() {
    // The second name is refused by the drive before anything is written for it
    let long = "n".repeat(300);
    let (root, _outside, dest) = setup();
    for second in ["b.txt", long.as_str()] {
        let entries: [Entry; 2] = [
            ("a.txt", Some(b"first"), None),
            (second, Some(b"second"), None),
        ];
        let lost = |bytes: &[u8], password: &str| {
            let kept = tempfile::tempdir().unwrap();
            let archive = kept.path().join("archive.7z");
            fs::write(&archive, bytes).unwrap();
            // A write is refused too when the name is, so only the first case needs the fault
            let _storage = (second == "b.txt").then(|| Disconnect::at(Stage::Write, &dest));
            let password = Some(password.to_owned());
            let error = extract(
                &archive,
                &dest,
                root.path(),
                &password,
                &Controller::default(),
            )
            .unwrap_err();
            assert_eq!(fs::read(&archive).unwrap(), bytes);
            error
        };
        let expected = lost(&sevenz_lzma2(&entries), "password").to_string();
        assert!(expected.starts_with("Writing to"), "{expected}");
        for headers in [false, true] {
            let error = lost(&sevenz_encrypted(&entries, "password", headers), "password");
            assert!(!asks_for_password(&error), "{headers}: {error:?}");
            assert_eq!(error.to_string(), expected, "{headers}");
        }
    }
}

#[test]
fn damaged_7z_without_encryption_is_damaged_even_with_a_password() {
    let (root, _outside, dest) = setup();
    let bytes = include_bytes!("../../samples/archive/fixture.7z");
    let mut data = bytes.to_vec();
    data[33] ^= 0xff;
    let mut headers = bytes.to_vec();
    let last = headers.len() - 10;
    headers[last] ^= 0xff;
    for (what, damaged) in [
        ("data", data),
        ("headers", headers),
        ("cut", bytes[..bytes.len() - 10].to_vec()),
    ] {
        for password in [None, Some("password")] {
            let (extracted, tested) = fail_7z(&damaged, password, &dest, root.path());
            for error in [extracted, tested] {
                assert!(!asks_for_password(&error), "{what}: {error:?}");
                assert!(
                    error.to_string().contains("damaged or is not a valid 7z"),
                    "{what} {password:?}: {error}"
                );
            }
        }
    }
}

#[test]
fn wrong_or_missing_password_for_7z_is_asked_for() {
    let (root, _outside, dest) = setup();
    let entries: [Entry; 1] = [("a.txt", Some(b"first"), None)];
    for headers in [false, true] {
        let encrypted = sevenz_encrypted(&entries, "password", headers);
        for password in [None, Some("wrong")] {
            let (extracted, tested) = fail_7z(&encrypted, password, &dest, root.path());
            assert!(
                asks_for_password(&extracted),
                "{headers} {password:?}: {extracted:?}"
            );
            assert!(
                asks_for_password(&tested),
                "{headers} {password:?}: {tested:?}"
            );
        }
    }
    let fixture = include_bytes!("../../samples/archive/fixture-encrypted.7z");
    let (extracted, tested) = fail_7z(fixture, Some("wrong"), &dest, root.path());
    assert!(asks_for_password(&extracted), "{extracted:?}");
    assert!(asks_for_password(&tested), "{tested:?}");
}

/// Runs `at_data` when the packed data of a 7z archive is first read, which starts right after
/// the start header, while the headers are read from the end. Its error fails that read.
struct AtData {
    archive: io::Cursor<Vec<u8>>,
    at_data: Box<dyn Fn() -> io::Result<()>>,
}

impl Read for AtData {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.archive.position() == 32 {
            (self.at_data)()?;
        }
        self.archive.read(buf)
    }
}

impl io::Seek for AtData {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.archive.seek(pos)
    }
}

/// A source of `bytes` that cancels `controller` when the packed data is first read.
fn cancelling_at_data(bytes: Vec<u8>, controller: &Controller) -> AtData {
    let controller = controller.clone();
    AtData {
        archive: io::Cursor::new(bytes),
        at_data: Box::new(move || {
            controller.cancel();
            Ok(())
        }),
    }
}

#[test]
fn cancelled_encrypted_7z_is_neither_a_password_question_nor_a_pass() {
    let entries: [Entry; 3] = [
        ("a.txt", Some(b"first"), None),
        ("b.txt", Some(b"second"), None),
        ("c.txt", Some(b"third"), None),
    ];
    let (_root, _outside, dest) = setup();
    for headers in [false, true] {
        let bytes = sevenz_encrypted(&entries, "password", headers);
        let kept = tempfile::tempdir().unwrap();
        let archive = kept.path().join("archive.7z");
        fs::write(&archive, &bytes).unwrap();
        let controller = Controller::default();
        let cancelling = cancelling_at_data(bytes.clone(), &controller);
        let encrypted = Cell::new(false);
        let source = Controlled::new(cancelling, controller.clone());
        let error =
            sevenz_extract(source, Some("password"), &encrypted, &dest, &controller).unwrap_err();
        assert!(
            encrypted.get() && controller.is_cancelled(),
            "{headers} {error:?} {}",
            encrypted.get()
        );
        let error = sevenz_error(error, || "damaged".into(), "archive.7z", true, &controller);
        assert!(!asks_for_password(&error), "{headers}: {error:?}");

        let controller = Controller::default();
        let cancelling = cancelling_at_data(bytes, &controller);
        let source = Controlled::new(cancelling, controller.clone());
        let error = check_7z(source, Some("password"), &Cell::new(false), &controller).unwrap_err();
        let error = sevenz_error(error, || "damaged".into(), "archive.7z", true, &controller);
        assert!(!asks_for_password(&error), "{headers}: {error:?}");
        assert!(controller.is_cancelled());
        // The test reports a stop, never that the archive passed
        assert!(verify(&archive, &Some("password".into()), &controller).is_err());
    }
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

/// A TAR of `entries`: a name, a type, the data or link target, and a mode.
fn tar_of(entries: &[(&str, tar::EntryType, &[u8], u32)]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for &(name, kind, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_mtime(1);
        if kind.is_symlink() || kind.is_hard_link() {
            header.set_size(0);
            builder
                .append_link(
                    &mut header,
                    name,
                    Path::new(std::str::from_utf8(data).unwrap()),
                )
                .unwrap();
        } else {
            header.set_size(data.len() as u64);
            builder.append_data(&mut header, name, data).unwrap();
        }
    }
    builder.into_inner().unwrap()
}

#[test]
fn tar_with_pipes_unpacks_at_once_and_writes_to_none() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};

    let root = tempfile::tempdir().unwrap();
    let pipe = root.path().join("pipe");
    let c_path = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    // Keeps a write to the pipe from blocking, so that it would show
    let mut reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&pipe)
        .unwrap();
    use tar::EntryType::{Fifo, Regular, Symlink};
    let archive = root.path().join("pipes.tar");
    fs::write(
        &archive,
        tar_of(&[
            ("inner-pipe", Fifo, b"", 0o644),
            ("to-inner", Symlink, b"inner-pipe", 0o777),
            ("to-outer", Symlink, pipe.as_os_str().as_bytes(), 0o777),
            ("file", Regular, b"data", 0o644),
            // A folder reached through a link that then leads to the pipe
            ("hop", Symlink, b".", 0o777),
            ("hop/through", Regular, b"data", 0o644),
            ("hop/sub/deeper", Regular, b"data", 0o644),
            ("hop", Symlink, pipe.as_os_str().as_bytes(), 0o777),
        ]),
    )
    .unwrap();
    let dest = root.path().join("dest");
    fs::create_dir(&dest).unwrap();

    let (done, finished) = std::sync::mpsc::channel();
    let (from, to) = (archive.clone(), dest.clone());
    std::thread::spawn(move || {
        let result = extract(&from, &to, &to, &None, &Controller::default());
        done.send(result.map_err(|e| e.to_string())).unwrap();
    });
    let result = finished.recv_timeout(Duration::from_secs(5));
    if result.is_err() {
        // Lets an extraction stuck on the pipe go on, then fails
        drop(
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&pipe),
        );
        panic!("extraction did not finish");
    }
    assert!(result.unwrap().unwrap().is_empty());

    let inner = fs::symlink_metadata(dest.join("inner-pipe")).unwrap();
    assert!(inner.file_type().is_fifo());
    assert_eq!(fs::read(dest.join("file")).unwrap(), b"data");
    assert_eq!(fs::read(dest.join("through")).unwrap(), b"data");
    assert_eq!(fs::read(dest.join("sub/deeper")).unwrap(), b"data");
    assert_eq!(fs::read_link(dest.join("to-outer")).unwrap(), pipe);
    assert_eq!(fs::read_link(dest.join("hop")).unwrap(), pipe);
    assert!(fs::symlink_metadata(&pipe).unwrap().file_type().is_fifo());
    let mut written = Vec::new();
    match reader.read_to_end(&mut written) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
        Err(e) => panic!("{e}"),
    }
    assert!(written.is_empty());
}

/// A TAR of one empty item, its name written as it is, with an old header or a GNU one.
fn tar_of_one(name: &str, kind: tar::EntryType, old: bool) -> Vec<u8> {
    let mut header = if old {
        tar::Header::new_old()
    } else {
        tar::Header::new_gnu()
    };
    header.set_entry_type(kind);
    header.set_mode(0o4620);
    header.set_mtime(1_000_000);
    header.set_size(0);
    header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    header.set_cksum();
    let mut builder = tar::Builder::new(Vec::new());
    builder.append(&header, io::empty()).unwrap();
    builder.into_inner().unwrap()
}

/// Everything below `dir` with its kind, mode and time of change, without following links.
fn listing(dir: &Path) -> Vec<(PathBuf, fs::FileType, u32, SystemTime)> {
    let mut items: Vec<_> = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.metadata().unwrap();
            (
                entry.path().strip_prefix(dir).unwrap().to_path_buf(),
                metadata.file_type(),
                metadata.permissions().mode() & 0o7777,
                metadata.modified().unwrap(),
            )
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items
}

/// Compares with what the library alone makes of each name: only the empty file in the place of a
/// pipe or device differs.
#[test]
fn pipes_and_devices_are_found_where_the_library_puts_them() {
    use std::os::unix::fs::FileTypeExt;
    use tar::EntryType::{Block, Char, Fifo};

    let names = [
        "pipe",
        "run/pipe",
        "./run/pipe",
        "/run/pipe",
        "run//./pipe",
        "../pipe",
        "run/../pipe",
        "run/pipe/",
        "./",
        "/",
    ];
    let mut replaced = 0;
    for (name, old) in names.iter().flat_map(|name| [(name, false), (name, true)]) {
        for kind in [Fifo, Char, Block] {
            let case = format!("{name} {kind:?} {old}");
            let tar = tar_of_one(name, kind, old);
            let (_root, _outside, dest) = setup();
            let (_other, _outside, expected) = setup();
            tar::Archive::new(&tar[..]).unpack(&expected).unwrap();

            let left_out = unpack_tar(&tar[..], &dest, &Controller::default()).unwrap();

            let (mut items, mut library) = (listing(&dest), listing(&expected));
            if let Some(at) = library.iter().position(|item| item.1.is_file()) {
                replaced += 1;
                let (path, _, mode, modified) = library.remove(at);
                if kind == Fifo {
                    let (pipe, kind, pipe_mode, pipe_modified) = items.remove(at);
                    assert!(kind.is_fifo(), "{case}");
                    assert_eq!(
                        (&pipe, pipe_mode, pipe_modified),
                        (&path, mode, modified),
                        "{case}"
                    );
                    assert_eq!(mode, 0o620, "{case}");
                    assert!(left_out.is_empty(), "{case}");
                } else {
                    assert_eq!(left_out, [path], "{case}");
                }
            } else {
                assert!(left_out.is_empty(), "{case}");
            }
            let shape = |items: Vec<(PathBuf, fs::FileType, u32, SystemTime)>| {
                Vec::from_iter(items.into_iter().map(|item| (item.0, item.1, item.2)))
            };
            assert_eq!(shape(items), shape(library), "{case}");
        }
    }
    // Five names lead to a file with both headers, and the one with a slash at its end with a GNU one
    assert!(replaced >= 30, "{replaced}");
}

#[test]
fn pipes_a_drive_cannot_hold_and_devices_are_left_out_and_named() {
    use rustix::io::Errno;
    use std::os::unix::fs::FileTypeExt;
    use tar::EntryType::{Char, Directory, Fifo, Link, Regular, Symlink};

    let tar = tar_of(&[
        ("run/", Directory, b"", 0o555),
        ("run/pipe", Fifo, b"", 0o644),
        ("run/second-name", Link, b"run/pipe", 0o644),
        ("run/third-name", Link, b"./run/second-name", 0o644),
        ("run/alias", Symlink, b"pipe", 0o777),
        ("run/hard-to-alias", Link, b"run/alias", 0o644),
        // Reached through a link that then leads elsewhere
        ("hop", Symlink, b"run", 0o777),
        ("hop/through", Fifo, b"", 0o644),
        ("hop", Symlink, b"..", 0o777),
        ("run/newer", Fifo, b"", 0o644),
        ("run/newer", Regular, b"file", 0o644),
        ("run/link-to-newer", Link, b"run/newer", 0o644),
        ("null", Char, b"", 0o666),
        ("file", Regular, b"data", 0o644),
    ]);
    let extracted = |refusal: Option<Errno>, lost: bool| {
        let (root, _outside, dest) = setup();
        let archive = root.path().join("a.tar");
        fs::write(&archive, &tar).unwrap();
        let _drive = refusal.map(|error| {
            destination::fault::RefusedPipe::in_folder(&root.path().canonicalize().unwrap(), error)
        });
        let _lost =
            lost.then(|| Disconnect::at(Stage::Write, &root.path().canonicalize().unwrap()));
        let result = extract(&archive, &dest, &dest, &None, &Controller::default());
        if result.is_ok() {
            fs::set_permissions(dest.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        (result, root, dest)
    };
    let names = |dest: &Path| Vec::from_iter(listing(dest).into_iter().map(|item| item.0));

    let (left_out, _root, dest) = extracted(None, false);
    assert_eq!(left_out.unwrap(), [Path::new("null")]);
    for name in [
        "run/pipe",
        "run/second-name",
        "run/third-name",
        "run/through",
    ] {
        let metadata = fs::symlink_metadata(dest.join(name)).unwrap();
        assert!(metadata.file_type().is_fifo(), "{name}");
    }

    // What sshfs and a kernel filesystem without pipes, a desktop-mounted share, and an rclone
    // mount answered
    for refusal in [Errno::PERM, Errno::NOSYS, Errno::IO] {
        let (left_out, _root, dest) = extracted(Some(refusal), false);
        assert_eq!(
            left_out.unwrap(),
            [
                "null",
                "run/pipe",
                "run/second-name",
                "run/third-name",
                "run/through"
            ]
            .map(Path::new),
            "{refusal}"
        );
        assert_eq!(
            names(&dest),
            [
                "file",
                "hop",
                "run",
                "run/alias",
                "run/hard-to-alias",
                "run/link-to-newer",
                "run/newer"
            ]
            .map(Path::new),
            "{refusal}"
        );
        assert_eq!(fs::read(dest.join("run/link-to-newer")).unwrap(), b"file");
    }

    // A drive that takes no files any more either
    let (failed, _root, dest) = extracted(Some(Errno::NOSPC), true);
    assert_eq!(
        failed
            .unwrap_err()
            .to_string()
            .replace(['\u{2068}', '\u{2069}'], ""),
        format!(
            "Writing \"run/pipe\" from the archive to \"{}\" failed: {}",
            dest.display(),
            io::Error::from_raw_os_error(libc::ENOSPC)
        )
    );
}

#[test]
fn tar_entries_their_owner_may_not_read_keep_their_modes() {
    use tar::EntryType::{Directory, Regular};
    let (root, _outside, dest) = setup();
    let archive = root.path().join("locked.tar");
    fs::write(
        &archive,
        tar_of(&[
            ("closed/", Directory, b"", 0o300),
            ("closed/secret", Regular, b"secret", 0o000),
            ("closed/sub/", Directory, b"", 0o000),
        ]),
    )
    .unwrap();

    extract(&archive, &dest, &dest, &None, &Controller::default()).unwrap();

    let mode = |path: &str| {
        fs::symlink_metadata(dest.join(path))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("closed/secret"), 0o000);
    assert_eq!(mode("closed/sub"), 0o000);
    assert_eq!(mode("closed"), 0o300);
    // Let the temporary folder be removed
    fs::set_permissions(dest.join("closed"), fs::Permissions::from_mode(0o700)).unwrap();
}

/// Extracts the TAR made by `build` for the folder it is unpacked into, as the app does.
fn extract_tar_new(build: impl FnOnce(&Path) -> Vec<u8>) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("archive.tar");
    let controller = Controller::default();
    let out =
        crate::operation::extraction::into_new_folder(root.path(), "out", &controller, |dir| {
            fs::write(&archive, build(dir)).unwrap();
            extract(&archive, dir, root.path(), &None, &controller).map(drop)
        })
        .unwrap();
    (root, out)
}

#[test]
fn deep_tar_is_saved_and_published() {
    // Holding a folder open for each level would pass the usual limit of 1,024 open files
    let deep = vec!["a"; 600].join("/");
    let (_root, out) = extract_tar_new(|_| {
        tar_of(&[(
            &format!("{deep}/file"),
            tar::EntryType::Regular,
            b"data",
            0o644,
        )])
    });
    assert_eq!(fs::read(out.join(&deep).join("file")).unwrap(), b"data");
}

#[test]
fn file_written_through_a_short_link_near_the_path_limit_is_saved() {
    use tar::EntryType::{Regular, Symlink};
    let (_root, out) = extract_tar_new(|dir| {
        // Folders of at most 100 bytes, whose full name is a few bytes short of 4,096
        let length = 4088 - dir.as_os_str().len() - 1;
        let mut names: Vec<String> = Vec::new();
        let mut long = 0;
        while long < length {
            let name = (length - long).saturating_sub(1).clamp(1, 100);
            long += name + usize::from(!names.is_empty());
            names.push("l".repeat(name));
        }
        let long = names.join("/");
        // Each link leads 8 folders further, through the one before it, and the last is short
        let mut entries = vec![(format!("{long}/x"), Regular, String::new())];
        let parts: Vec<_> = names.chunks(8).collect();
        for (i, part) in parts.iter().enumerate() {
            let through = match i {
                0 => String::new(),
                _ => format!("link{}/", i - 1),
            };
            let target = format!("{through}{}", part.join("/"));
            assert!(target.len() < 1000, "{}", target.len());
            let name = if i + 1 == parts.len() {
                "short".to_owned()
            } else {
                format!("link{i}")
            };
            entries.push((name, Symlink, target));
        }
        // Its full name is longer than 4,095 bytes
        assert!(dir.join(&long).join("file.txt").as_os_str().len() > 4095);
        entries.push(("short/file.txt".to_owned(), Regular, "data".into()));
        let entries: Vec<_> = entries
            .iter()
            .map(|(name, kind, data)| (name.as_str(), *kind, data.as_bytes(), 0o755))
            .collect();
        tar_of(&entries)
    });
    assert_eq!(fs::read(out.join("short/file.txt")).unwrap(), b"data");
}

#[test]
fn tar_into_a_folder_its_owner_may_not_list_is_saved_and_keeps_its_mode() {
    let (_root, out) = extract_tar_new(|dir| {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o2300)).unwrap();
        tar_of(&[("file", tar::EntryType::Regular, b"data", 0o644)])
    });
    assert_eq!(fs::read(out.join("file")).unwrap(), b"data");
    assert_eq!(
        fs::metadata(&out).unwrap().permissions().mode() & 0o7777,
        0o2300
    );
    // Let the temporary folder be removed
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn saving_empty_tar_does_not_change_folder_permissions() {
    use std::os::unix::fs::MetadataExt;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("folder");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o2100)).unwrap();
    let before = fs::metadata(&dir).unwrap();
    // An empty TAR does not need to change the folder at all. A temporary chmod, even
    // if restored, would update its ctime. Wait beyond the filesystem clock tick.
    std::thread::sleep(Duration::from_millis(20));
    unpack_tar(&tar_of(&[])[..], &dir, &Controller::default()).unwrap();
    let after = fs::metadata(&dir).unwrap();
    assert_eq!(after.mode(), before.mode());
    assert_eq!(
        (after.ctime(), after.ctime_nsec()),
        (before.ctime(), before.ctime_nsec())
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn tar_cancelled_while_saving_publishes_nothing() {
    use tar::EntryType::{Directory, Regular};
    let bytes = tar_of(&[
        ("locked/", Directory, b"", 0o555),
        ("locked/one", Regular, b"first file", 0o644),
        ("two", Regular, b"second file", 0o644),
    ]);
    let controller = Controller::default();
    // Cancels once the archive is read to its end, when only saving is left
    struct CancelAtEnd(io::Cursor<Vec<u8>>, Controller);
    impl Read for CancelAtEnd {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = self.0.read(buf)?;
            if count == 0 {
                self.1.cancel();
            }
            Ok(count)
        }
    }
    let archive = CancelAtEnd(io::Cursor::new(bytes), controller.clone());
    let root = tempfile::tempdir().unwrap();
    let unpacked = std::cell::Cell::new(false);

    crate::operation::extraction::into_new_folder(root.path(), "out", &controller, |dir| {
        let result = unpack_tar(archive, dir, &controller);
        unpacked.set(fs::read(dir.join("two")).is_ok_and(|data| data == b"second file"));
        result
            .map(drop)
            .map_err(|e| OperationError::from_err(e, &controller))
    })
    .unwrap_err();

    assert!(unpacked.get());
    assert!(controller.is_cancelled());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

/// The message of extracting an archive called `name` with the content `bytes`, as the app does,
/// without the marks around names, and the destination it names.
fn refused(name: &str, bytes: &[u8]) -> (String, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join(name);
    fs::write(&archive, bytes).unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let controller = Controller::default();
    let error = crate::operation::extraction::into_new_folder(&out, "new", &controller, |dir| {
        extract(&archive, dir, &out, &None, &controller).map(drop)
    })
    .unwrap_err();
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "{name}");
    let message = error.to_string().replace(['\u{2068}', '\u{2069}'], "");
    (message, out)
}

/// The library passes the system's error on in different ways, for some items only as text. The
/// items here are refused on every drive, as another item is in their place or by their name.
#[test]
fn item_the_drive_refuses_is_named_with_its_path_in_the_archive() {
    use tar::EntryType::{Directory, Link, Regular, Symlink};

    let long = format!("sub/{}", "n".repeat(300));
    let file = ("sub/file", Regular, &b"data"[..], 0o644);
    let below = ("sub/there/file", Regular, &b"data"[..], 0o644);
    let tars = [
        (
            "sub/there",
            libc::EISDIR,
            [below, ("sub/there", Symlink, b"file", 0o777)],
        ),
        (
            "sub/there",
            libc::EEXIST,
            [
                ("sub/there", Regular, b"data", 0o644),
                ("sub/there", Link, b"sub/there", 0o644),
            ],
        ),
        (
            "sub/file/",
            libc::EEXIST,
            [file, ("sub/file/", Directory, b"", 0o755)],
        ),
        (
            "sub/file/below",
            libc::ENOTDIR,
            [file, ("sub/file/below", Regular, b"", 0o644)],
        ),
        (
            "sub/link",
            libc::ENOENT,
            [file, ("sub/link", Link, b"missing", 0o644)],
        ),
        (
            &long,
            libc::ENAMETOOLONG,
            [file, (&long, Regular, b"data", 0o644)],
        ),
    ];
    let mut cases = Vec::new();
    for (item, code, entries) in &tars {
        let tar = tar_of(entries);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gzip.write_all(&tar).unwrap();
        cases.push(("a.tar.gz", *item, *code, gzip.finish().unwrap()));
        cases.push(("a.tar", *item, *code, tar));
    }
    let options = SimpleFileOptions::default();
    let too_long = build_zip(|zip| zip.start_file(&long, options).unwrap());
    let link_over_folder = build_zip(|zip| {
        zip.add_directory("sub/there/", options).unwrap();
        zip.add_symlink("sub/there", "file", options).unwrap();
    });
    for (item, code, zip) in [
        (long.as_str(), libc::ENAMETOOLONG, too_long),
        ("sub/there", libc::EEXIST, link_over_folder),
    ] {
        cases.push(("a.zip", item, code, zip.into_inner().into_inner()));
    }

    for (name, item, code, bytes) in cases {
        let (message, out) = refused(name, &bytes);
        let cause = io::Error::from_raw_os_error(code);
        assert_eq!(
            message,
            format!(
                "Writing \"{item}\" from the archive to \"{}\" failed: {cause}",
                out.display()
            ),
            "{name}"
        );
    }
}

/// The library notices a lost destination first when it looks up the folder of the next item.
#[test]
fn destination_lost_between_two_tar_items_is_not_damage() {
    use tar::EntryType::{Directory, Link, Regular, Symlink};

    type Lose = fn(&Path);
    let losses: [(i32, Lose); 2] = [
        (libc::EACCES, |staging| {
            fs::set_permissions(staging, fs::Permissions::from_mode(0o000)).unwrap();
        }),
        (libc::ENOENT, |staging| {
            fs::remove_dir_all(staging.join("folder")).unwrap();
        }),
    ];
    /// Loses the destination once the first item is read, and gives no data itself.
    struct LoseNow<'a>(Lose, &'a Path);
    impl Read for LoseNow<'_> {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            (self.0)(self.1);
            Ok(0)
        }
    }
    for (code, lose) in losses {
        for (item, kind, data) in [
            ("two", Regular, &b"data"[..]),
            ("sub/two", Regular, b"data"),
            ("link", Symlink, b"one"),
            ("hard", Link, b"one"),
            ("sub/", Directory, b""),
        ] {
            let (_root, _outside, staging) = setup();
            let folder = staging.join("folder");
            fs::create_dir(&folder).unwrap();
            let tar = tar_of(&[("one", Regular, b"data", 0o644), (item, kind, data, 0o755)]);
            // A header and one block of data
            let (first, second) = tar.split_at(1024);
            let reader = first.chain(LoseNow(lose, &staging)).chain(second);
            let controller = Controller::default();

            let error = unpack_tar(reader, &folder, &controller).unwrap_err();
            fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).unwrap();

            let to = Path::new("/media/share");
            let shown = write_failure(&error, &FirstError::default(), to, &controller)
                .unwrap_or_else(|| read_error(error, || "damaged".into(), &controller))
                .to_string()
                .replace(['\u{2068}', '\u{2069}'], "");
            let cause = io::Error::from_raw_os_error(code);
            assert_eq!(
                shown,
                format!("Writing \"{item}\" from the archive to \"/media/share\" failed: {cause}")
            );
        }
    }
}

/// On a lost mount the library drops the system's error and reports the next item as outside of the
/// new folder, just as an item behind a link that leads out of it.
#[test]
fn tar_item_called_outside_is_damage_only_while_the_destination_answers() {
    use tar::EntryType::{Regular, Symlink};

    let tar = tar_of(&[
        ("out", Symlink, b"..", 0o777),
        ("out/file", Regular, b"data", 0o644),
    ]);
    for lost in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("a.tar");
        fs::write(&archive, &tar).unwrap();
        let share = root.path().join("share");
        let folder = share.join("staging/folder");
        fs::create_dir_all(&folder).unwrap();
        let _storage = lost.then(|| Disconnect::at(Stage::Write, &share));

        let error = extract(&archive, &folder, &share, &None, &Controller::default()).unwrap_err();

        let expected = if lost {
            format!(
                "Writing \"out/file\" from the archive to \"{}\" failed: {}",
                share.display(),
                io::Error::from_raw_os_error(libc::ENOTCONN)
            )
        } else {
            "\"a.tar\" is damaged or is not a valid TAR archive.".into()
        };
        let shown = error.to_string().replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(shown, expected);
    }
}

#[test]
fn failure_to_read_a_tar_inside_an_item_shows_only_the_cause() {
    let tar = tar_of(&[("file", tar::EntryType::Regular, &[b'x'; 4096], 0o644)]);
    struct Lost;
    impl Read for Lost {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(libc::EIO))
        }
    }
    let source = FirstError::default();
    let reader = Recorded::new((&tar[..1024]).chain(Lost), source.clone());
    let (_root, _outside, dest) = setup();
    let controller = Controller::default();

    let error = unpack_tar(reader, &dest, &controller).unwrap_err();

    assert!(write_failure(&error, &source, &dest, &controller).is_none());
    let shown = read_error(error, || "damaged".into(), &controller).to_string();
    assert_eq!(shown, io::Error::from_raw_os_error(libc::EIO).to_string());
}

#[test]
fn read_only_folders_extract_with_what_is_in_them() {
    use tar::EntryType::{Directory, Regular};
    let tar = tar_of(&[
        ("locked/", Directory, b"", 0o555),
        ("locked/sub/", Directory, b"", 0o555),
        ("locked/sub/file", Regular, b"data", 0o444),
    ]);
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let read_only = SimpleFileOptions::default().unix_permissions(0o555);
    zip.add_directory("locked/", read_only).unwrap();
    zip.add_directory("locked/sub/", read_only).unwrap();
    zip.start_file("locked/sub/file", read_only).unwrap();
    zip.write_all(b"data").unwrap();
    let zip = zip.finish().unwrap().into_inner();

    for (name, bytes) in [("a.tar", tar), ("a.zip", zip)] {
        let (root, _outside, dest) = setup();
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();
        extract(&archive, &dest, &dest, &None, &Controller::default()).unwrap();
        let folders = [dest.join("locked"), dest.join("locked/sub")];
        assert_eq!(
            fs::read(folders[1].join("file")).unwrap(),
            b"data",
            "{name}"
        );
        for folder in folders {
            let mode = fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o555, "{name} {folder:?}");
            // Let the temporary folder be removed
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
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

#[test]
fn encrypted_7z_that_cannot_be_read_names_the_drive_not_the_password() {
    let entries: [Entry; 1] = [("a.txt", Some(b"first"), None)];
    let (_root, _outside, dest) = setup();
    for headers in [false, true] {
        let bytes = sevenz_encrypted(&entries, "password", headers);
        let failing = || AtData {
            archive: io::Cursor::new(bytes.clone()),
            at_data: Box::new(|| Err(io::Error::from_raw_os_error(libc::EIO))),
        };
        let controller = Controller::default();
        let error = sevenz_extract(
            failing(),
            Some("password"),
            &Cell::new(false),
            &dest,
            &controller,
        )
        .unwrap_err();
        let extracted = sevenz_error(error, || "damaged".into(), "archive.7z", true, &controller);
        let controller = Controller::default();
        let error =
            check_7z(failing(), Some("password"), &Cell::new(false), &controller).unwrap_err();
        let tested = sevenz_error(error, || "damaged".into(), "archive.7z", true, &controller);
        for error in [extracted, tested] {
            let shown = error.to_string();
            assert!(!asks_for_password(&error), "{headers}: {shown}");
            assert!(shown.contains("Input/output error"), "{headers}: {shown}");
            assert!(!shown.contains("MaybeBadPassword"), "{headers}: {shown}");
        }
    }
}
