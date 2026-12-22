use super::*;
use std::collections::BTreeMap;
use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, unstable::write::FileOptionsExt};

// Made by Info-ZIP, by GNU tar with gzip and by 7-Zip, not by the crates that read them. The
// 7z files hold the same two files; one is encrypted, with the password "password", and one
// is compressed with Deflate64, which cannot be read.
const ZIP: &[u8] = include_bytes!("../../samples/archive/fixture.zip");
const SEVENZ: &[u8] = include_bytes!("../../samples/archive/fixture.7z");
const SEVENZ_ENCRYPTED: &[u8] = include_bytes!("../../samples/archive/fixture-encrypted.7z");
const SEVENZ_DEFLATE64: &[u8] = include_bytes!("../../samples/archive/fixture-deflate64.7z");
const TGZ: &[u8] = include_bytes!("../../samples/archive/fixture.tar.gz");

/// Verifies `bytes` stored as `name`, and checks that this left the folder as it was.
fn check(name: &str, bytes: &[u8], password: Option<&str>) -> Result<(), OperationError> {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(name);
    fs::write(&path, bytes).unwrap();
    let listing = || -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        walkdir::WalkDir::new(tmp.path())
            .into_iter()
            .map(|e| e.unwrap().into_path())
            .map(|path| (path.clone(), fs::read(path).ok()))
            .collect()
    };
    let before = listing();
    let result = verify(&path, &password.map(str::to_owned), &Controller::default());
    assert_eq!(listing(), before, "{name}: verifying changed the folder");
    result
}

#[track_caller]
fn passes(name: &str, bytes: &[u8]) {
    if let Err(error) = check(name, bytes, None) {
        panic!("{name}: {error}");
    }
}

#[track_caller]
fn fails(name: &str, bytes: &[u8]) {
    let error = check(name, bytes, None).expect_err(name);
    assert!(
        matches!(error.kind, OperationErrorType::Damaged(_)),
        "{name}: {error:?}"
    );
    let error = error.to_string();
    assert!(error.contains("is damaged or is not"), "{name}: {error}");
}

/// The test could not tell, so it neither passes nor claims damage.
#[track_caller]
fn incomplete(name: &str, bytes: &[u8], password: Option<&str>) -> String {
    let error = check(name, bytes, password).expect_err(name);
    assert!(
        !matches!(error.kind, OperationErrorType::Damaged(_)),
        "{name}: {error:?}"
    );
    error.to_string()
}

fn zip_of(entries: &[(&str, &[u8])], options: SimpleFileOptions) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn stored() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
}

fn gzip(bytes: &[u8], level: u32) -> Vec<u8> {
    let level = flate2::Compression::new(level);
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), level);
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn zstd_frame(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    encoder.include_checksum(true).unwrap();
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// Two files, the first long enough to need several reads.
fn tar_of_two() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [("first", vec![b'a'; 300_000]), ("second", b"two".to_vec())] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, name, &data[..]).unwrap();
    }
    tar.into_inner().unwrap()
}

fn position(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap()
}

fn flipped(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[at] ^= 0x01;
    bytes
}

#[test]
fn valid_archives_pass() {
    passes("fixture.zip", ZIP);
    passes("fixture.tar.gz", TGZ);
    passes("misnamed.txt", ZIP);
    passes("fixture.7z", SEVENZ);
    passes("misnamed.txt", SEVENZ);
    check("encrypted.7z", SEVENZ_ENCRYPTED, Some("password")).unwrap();

    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    writer.add_directory("folder/", stored()).unwrap();
    writer.add_symlink("link", "folder", stored()).unwrap();
    for (name, method) in [
        ("stored", CompressionMethod::Stored),
        ("deflated", CompressionMethod::Deflated),
        ("bzip2", CompressionMethod::Bzip2),
        ("zstd", CompressionMethod::Zstd),
        ("xz", CompressionMethod::Xz),
    ] {
        let options = SimpleFileOptions::default().compression_method(method);
        writer.start_file(name, options).unwrap();
        writer.write_all(&b"contents ".repeat(40_000)).unwrap();
    }
    writer.start_file("empty", stored()).unwrap();
    passes("methods.zip", &writer.finish().unwrap().into_inner());
    passes("empty.zip", &zip_of(&[], stored()));
    // An entry may itself hold something that looks like an archive
    passes("nested.zip", &zip_of(&[("inner.zip", ZIP)], stored()));

    // Written without seeking back, so sizes and CRC follow each entry
    let mut writer = zip::ZipWriter::new_stream(Vec::new());
    writer.start_file("streamed", stored()).unwrap();
    writer.write_all(b"streamed").unwrap();
    passes("streamed.zip", &writer.finish().unwrap().into_inner());

    let tar = tar_of_two();
    passes("two.tgz", &gzip(&tar, 6));
    let (head, tail) = tar.split_at(1000);
    let members = [gzip(head, 6), gzip(tail, 6)].concat();
    passes("members.tgz", &members);
    passes("padded.tgz", &[&members[..], &[0; 20_000]].concat());
}

#[test]
fn zstd_tar_passes_and_every_truncation_fails() {
    let tar = tar_of_two();
    let frame = zstd_frame(&tar);
    passes("two.tar.zst", &frame);
    let (head, tail) = tar.split_at(1000);
    passes(
        "frames.tar.zst",
        &[zstd_frame(head), zstd_frame(tail)].concat(),
    );
    // An empty TAR is still a TAR
    passes("empty.tar.zst", &zstd_frame(&[0; 1024]));
    for len in 0..frame.len() {
        fails("cut.tar.zst", &frame[..len]);
    }
    // Not compressed at all
    fails("plain.tar.zst", &tar);
    fails("garbage.tar.zst", b"not a zstd stream");
    fails("two.tar.zst", &[&frame[..], b"garbage"].concat());
    // Compressed, but not a TAR
    fails(
        "text.tar.zst",
        &zstd_frame(&b"a single compressed file".repeat(100)),
    );
}

#[test]
fn damaged_zstd_tar_fails() {
    let frame = zstd_frame(&tar_of_two());
    // The checksum that ends the frame, and what it covers
    for at in [frame.len() - 4, frame.len() - 1, frame.len() / 2, 20] {
        fails("data.tar.zst", &flipped(&frame, at));
    }
}

#[test]
fn every_truncation_fails() {
    let two = zip_of(
        &[("first", b"first file"), ("inner.zip", ZIP), ("last", b"!")],
        stored(),
    );
    for (name, bytes) in [
        ("fixture.zip", ZIP),
        ("fixture.tar.gz", TGZ),
        ("nested.zip", &two[..]),
    ] {
        for len in 0..bytes.len() {
            fails(name, &bytes[..len]);
        }
    }
    // Inside the compressed data, past many whole TAR records
    let large = gzip(&tar_of_two(), 0);
    for len in [100_000, large.len() - 600, large.len() - 1] {
        fails("cut.tgz", &large[..len]);
    }
}

#[test]
fn damaged_zip_fails() {
    let text = b"some plain contents";
    let plain = zip_of(&[("one", text), ("two", b"second")], stored());
    let local = 0;
    let central = position(&plain, b"PK\x01\x02");
    let end = position(&plain, b"PK\x05\x06");
    for (what, at) in [
        ("data", position(&plain, text)),
        ("data of the last entry", position(&plain, b"second")),
        ("listed CRC", central + 16),
        ("listed size", central + 24),
        ("CRC in front of the entry", local + 14),
        ("name in front of the entry", local + 30),
        ("signature of the entry", local),
    ] {
        fails(&format!("{what}.zip"), &flipped(&plain, at));
    }
    // A list that leaves out the second entry
    let mut short = plain.clone();
    short[end + 8] = 1;
    short[end + 10] = 1;
    fails("unlisted.zip", &short);
    // Two entries of one name: only one of them could be read
    let mut twice = plain.clone();
    for at in 0..twice.len() - 3 {
        if &twice[at..at + 3] == b"two" {
            twice[at..at + 3].copy_from_slice(b"one");
        }
    }
    fails("twice.zip", &twice);

    let deflated = zip_of(&[("big", &b"abc".repeat(1000))], Default::default());
    fails("deflated.zip", &flipped(&deflated, 30 + "big".len() + 3));
    fails(
        "fixture.zip",
        &flipped(ZIP, position(ZIP, b"nested data\n")),
    );
}

#[test]
fn damaged_gzip_tar_fails() {
    // Stored blocks keep the TAR readable, so the changed byte is only seen by a checksum
    let tar = tar_of_two();
    let stored = gzip(&tar, 0);
    fails("data.tgz", &flipped(&stored, 5000));
    for (name, bytes) in [("fixture.tar.gz", TGZ), ("two.tgz", &stored[..])] {
        // CRC and length that end the file
        for at in bytes.len() - 8..bytes.len() {
            fails(name, &flipped(bytes, at));
        }
    }
    let (head, tail) = tar.split_at(1000);
    let first = gzip(head, 6);
    let members = [&first[..], &gzip(tail, 6)].concat();
    fails("second-member.tgz", &flipped(&members, members.len() - 5));
    fails("second-magic.tgz", &flipped(&members, first.len()));
    fails("garbage.tgz", &[TGZ, b"garbage"].concat());

    // Intact gzip around a broken TAR
    fails("header.tgz", &gzip(&flipped(&tar, 0), 6));
    fails("short-entry.tgz", &gzip(&tar[..100_000], 6));
    let second = position(&tar, b"second");
    fails("second-header.tgz", &gzip(&flipped(&tar, second), 6));
    fails("not-a-tar.tgz", &gzip(b"a single compressed file", 6));
}

#[test]
fn formats_that_cannot_be_tested_are_incomplete() {
    let text = gzip(b"a single compressed file", 6);
    // Disk images start with zeros, which would end a TAR before its first entry
    let image = gzip(&[&[0; 2048][..], b"file system"].concat(), 6);
    for (name, bytes) in [
        ("notes.gz", &text[..]),
        ("image.gz", &image),
        ("empty.gz", &gzip(b"", 6)),
        ("old.tar", &[0; 1024]),
        ("a.tar.xz", b"\xfd7zXZ\0 and more"),
        ("a.tar.bz2", b"BZh9 and more"),
    ] {
        let error = incomplete(name, bytes, None);
        assert!(error.contains("cannot be tested"), "{name}: {error}");
    }
    // Damage to a single compressed file is still found
    fails("cut.gz", &text[..text.len() - 4]);

    // A compression method this build does not know
    let mut unknown = zip_of(&[("one", b"contents")], stored());
    let central = position(&unknown, b"PK\x01\x02");
    unknown[8] = 77;
    unknown[central + 10] = 77;
    incomplete("method.zip", &unknown, None);
}

#[test]
fn damaged_7z_fails() {
    // Cut short anywhere, including inside the signature that tells what it is
    for len in 6..SEVENZ.len() {
        fails("cut.7z", &SEVENZ[..len]);
    }
    fails("only-signature.7z", &SEVENZ[..6]);
    // The start header, the packed data and the header that ends the file
    for at in [
        8,
        20,
        33,
        SEVENZ.len() / 2,
        SEVENZ.len() - 40,
        SEVENZ.len() - 1,
    ] {
        fails("flipped.7z", &flipped(SEVENZ, at));
    }
    // The signature and a version of the format alone make a file a 7z archive
    fails(
        "garbage.7z",
        b"7z\xbc\xaf\x27\x1c\0\x04 not an archive, but long enough",
    );
}

#[test]
fn unsupported_7z_is_explained_and_not_blamed_on_the_archive() {
    let error = incomplete("deflate64.7z", SEVENZ_DEFLATE64, None);
    assert!(error.contains("DEFLATE64"), "{error}");
    assert!(error.contains("cannot be read"), "{error}");
    // A version of the format that does not exist yet
    let mut future = SEVENZ.to_vec();
    future[6] = 1;
    let error = incomplete("future.7z", &future, None);
    assert!(!error.contains("damaged"), "{error}");
}

#[test]
fn encrypted_7z_needs_the_password() {
    for password in [None, Some("wrong")] {
        let error = check("secret.7z", SEVENZ_ENCRYPTED, password).unwrap_err();
        assert!(
            matches!(error.kind, OperationErrorType::PasswordRequired),
            "{password:?}: {error:?}"
        );
    }
    // A password does not get in the way of an archive without one
    check("plain.7z", SEVENZ, Some("unused")).unwrap();
    // Damage to what is encrypted cannot be told from a wrong password
    let error = check(
        "secret.7z",
        &flipped(SEVENZ_ENCRYPTED, 40),
        Some("password"),
    );
    let error = error.unwrap_err();
    assert!(
        !matches!(error.kind, OperationErrorType::Damaged(_)),
        "{error:?}"
    );
    // The checksum of the header's position is not encrypted
    let tail = flipped(SEVENZ_ENCRYPTED, SEVENZ_ENCRYPTED.len() - 20);
    fails("secret.7z", &tail);
}

#[test]
fn encrypted_zip_needs_the_password_and_checks_the_data() {
    let text = b"secret contents".repeat(100);
    let aes = stored().with_aes_encryption(AesMode::Aes256, "right");
    let legacy = stored().with_deprecated_encryption(b"right").unwrap();
    for options in [aes, legacy] {
        let bytes = zip_of(&[("secret", &text)], options);
        for password in [None, Some("wrong")] {
            let error = check("secret.zip", &bytes, password).unwrap_err();
            // The old encryption lets a few wrong passwords through to the checksum
            assert!(
                matches!(error.kind, OperationErrorType::PasswordRequired) || password.is_some(),
                "{error}"
            );
        }
        check("secret.zip", &bytes, Some("right")).unwrap();
        // With a password, damage to encrypted data cannot be told from a wrong one
        let damaged = flipped(&bytes, position(&bytes, b"PK\x01\x02") - 40);
        let error = incomplete("secret.zip", &damaged, Some("right"));
        assert!(error.contains("password may be wrong"), "{error}");
    }
    // A password does not get in the way of entries without one
    check("plain.zip", ZIP, Some("unused")).unwrap();
    let damaged = flipped(ZIP, position(ZIP, b"nested data\n"));
    let error = check("plain.zip", &damaged, Some("unused")).unwrap_err();
    assert!(
        matches!(error.kind, OperationErrorType::Damaged(_)),
        "{error}"
    );
}

#[test]
fn other_failures_are_not_blamed_on_the_archive() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, bytes) in [("a.zip", ZIP), ("a.tar.gz", TGZ)] {
        let path = tmp.path().join(name);
        let missing = verify(&path, &None, &Controller::default()).unwrap_err();
        assert!(!missing.to_string().contains("damaged"), "{missing}");

        fs::write(&path, bytes).unwrap();
        let controller = Controller::default();
        controller.cancel();
        let cancelled = verify(&path, &None, &controller).unwrap_err();
        assert!(!cancelled.to_string().contains("damaged"), "{cancelled}");
        assert!(controller.is_cancelled());
    }
    let folder = tmp.path().join("folder.zip");
    fs::create_dir(&folder).unwrap();
    for path in [folder, tmp.path().join("a.tar")] {
        if !path.exists() {
            fs::write(&path, [0; 1024]).unwrap();
        }
        let error = verify(&path, &None, &Controller::default()).unwrap_err();
        assert!(error.to_string().contains("cannot be tested"), "{error}");
    }
}
