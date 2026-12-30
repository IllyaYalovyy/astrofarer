use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

// Made by WinRAR, from the tests of libarchive; see samples/archive/README.md. The files in
// RAR4 are stored without compression.
const RAR4: &[u8] = include_bytes!("../../samples/archive/fixture.rar");
// One file of 20131111 bytes, compressed
const RAR4_COMPRESSED: &[u8] = include_bytes!("../../samples/archive/fixture-rar4-compressed.rar");
const RAR4_ENCRYPTED: &[u8] = include_bytes!("../../samples/archive/fixture-encrypted.rar");
const RAR5: &[u8] = include_bytes!("../../samples/archive/fixture-rar5.rar");
const RAR5_BLAKE2: &[u8] = include_bytes!("../../samples/archive/fixture-rar5-blake2.rar");
// A file with a hard link and a symlink to it, all with names beyond ASCII
const RAR5_LINKS: &[u8] = include_bytes!("../../samples/archive/fixture-rar5-links.rar");
// a.txt and c.txt are stored, b.txt and d.txt are compressed and encrypted
const RAR5_ENCRYPTED: &[u8] = include_bytes!("../../samples/archive/fixture-rar5-encrypted.rar");

// As unpacked by The Unarchiver, which does not use libarchive
const RAR4_COMPRESSED_SHA256: &str =
    "49a84a381599f749f93beaf486f3d661883d45659d9f46bfde9d34f72644f208";
const RAR5_SHA256: &str = "588870a2dade35c2650fbb7898c9a9c7f21fce7c281198604e8d0c9737f2c375";
const RAR5_BLAKE2_SHA256: &str = "1e98540238b2b13d1a22f4f4fa8e2eb6c66e24d46115ffdfafd3f3f981b212e7";

/// The packages recommend libarchive, and these tests need it.
fn require_libarchive() {
    assert!(
        libarchive::available(),
        "libarchive.so.13 is needed to read RAR archives"
    );
}

/// Extracts `bytes`, stored as `archive.rar`, into the empty folder `dest` of a new folder.
fn extract_rar(bytes: &[u8]) -> (tempfile::TempDir, Result<(), OperationError>) {
    require_libarchive();
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("archive.rar");
    fs::write(&archive, bytes).unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let result = extract(&archive, &dest, tmp.path(), &None, &Controller::default());
    fs::remove_file(archive).unwrap();
    (tmp, result.map(drop))
}

/// Tests `bytes` stored as `name`, and checks that this left the folder as it was.
fn check(name: &str, bytes: &[u8]) -> Result<(), OperationError> {
    require_libarchive();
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
    let result = verify(&path, &None, &Controller::default());
    assert_eq!(listing(), before, "{name}: testing changed the folder");
    result
}

#[track_caller]
fn passes(name: &str, bytes: &[u8]) {
    if let Err(error) = check(name, bytes) {
        panic!("{name}: {error}");
    }
}

#[track_caller]
fn fails(name: &str, bytes: &[u8]) {
    let error = check(name, bytes).expect_err(name);
    assert!(
        matches!(error.kind, OperationErrorType::Damaged(_)),
        "{name}: {error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("is damaged or is not a valid RAR"),
        "{name}: {error}"
    );
}

/// The test could not check everything, so it neither passes nor claims damage.
#[track_caller]
fn incomplete(name: &str, bytes: &[u8]) -> String {
    let error = check(name, bytes).expect_err(name);
    assert!(
        !matches!(error.kind, OperationErrorType::Damaged(_)),
        "{name}: {error:?}"
    );
    error.to_string()
}

fn unchecked(bytes: &[u8]) -> u64 {
    rar_unchecked_files(io::Cursor::new(bytes), &Controller::default()).unwrap()
}

fn sha256(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn flipped(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[at] ^= 0x10;
    bytes
}

fn position(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap()
}

/// The start of the RAR 4 file header holding `name`, and the size of that header.
fn rar4_header(bytes: &[u8], name: &[u8]) -> (usize, usize) {
    // The name follows 32 bytes of fixed fields in a header of type 0x74
    let block = position(bytes, name) - 32;
    assert_eq!(bytes[block + 2], 0x74);
    let size = u16::from_le_bytes([bytes[block + 5], bytes[block + 6]]);
    (block, size as usize)
}

/// Sets the CRC of the RAR 4 header at `block` to match what it holds.
fn rar4_seal(bytes: &mut [u8], block: usize, size: usize) {
    let crc = crc32(&bytes[block + 2..block + size]) as u16;
    bytes[block..block + 2].copy_from_slice(&crc.to_le_bytes());
}

/// `RAR4` with the entry `from` renamed to `to`, of the same length.
fn rar4_renamed(from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut bytes = RAR4.to_vec();
    let (block, size) = rar4_header(&bytes, from);
    bytes[block + 32..block + 32 + to.len()].copy_from_slice(to);
    rar4_seal(&mut bytes, block, size);
    bytes
}

/// `RAR5` with the CRC stored for its file set to zero, which libarchive takes for none.
fn rar5_without_crc() -> Vec<u8> {
    let mut bytes = RAR5.to_vec();
    let mut at = 8;
    loop {
        let mut fields = Rar5Fields(&bytes[at + 4..]);
        let size = fields.vint().unwrap() as usize;
        let start = bytes.len() - fields.0.len();
        let mut fields = Rar5Fields(&bytes[start..start + size]);
        let kind = fields.vint().unwrap();
        let flags = fields.vint().unwrap();
        let [_, data] = [0x01, 0x02].map(|flag| {
            if flags & flag != 0 {
                fields.vint().unwrap()
            } else {
                0
            }
        });
        if kind == 2 {
            let file_flags = fields.vint().unwrap();
            assert_eq!(file_flags & 0x04, 0x04, "a CRC is stored");
            fields.vint().unwrap();
            fields.vint().unwrap();
            if file_flags & 0x02 != 0 {
                fields.u32().unwrap();
            }
            let crc = start + size - fields.0.len();
            bytes[crc..crc + 4].fill(0);
            let sealed = crc32(&bytes[at + 4..start + size]);
            bytes[at..at + 4].copy_from_slice(&sealed.to_le_bytes());
            return bytes;
        }
        at = start + size + data as usize;
    }
}

/// `bytes`, a RAR 4 archive, with the entry `name` stored as made on Unix with `mode`.
fn rar4_with_mode(mut bytes: Vec<u8>, name: &[u8], mode: u32) -> Vec<u8> {
    // The first block follows the 7 bytes of the signature
    let mut at = 7;
    loop {
        let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        let (kind, flags, size) = (bytes[at + 2], u16_at(at + 3), u16_at(at + 5) as usize);
        let named = kind == 0x74 && u16_at(at + 26) as usize == name.len();
        if named && bytes[at + 32..].starts_with(name) {
            // The host system and the attributes
            bytes[at + 15] = 3;
            bytes[at + 28..at + 32].copy_from_slice(&mode.to_le_bytes());
            rar4_seal(&mut bytes, at, size);
            return bytes;
        }
        let data = if flags & 0x8000 != 0 {
            u32::from_le_bytes(bytes[at + 7..at + 11].try_into().unwrap()) as usize
        } else {
            0
        };
        at += size + data;
    }
}

#[test]
fn modes_of_rar_entries_are_kept_without_setuid() {
    let bytes = [
        (&b"testdir"[..], 0o40500),
        (b"testdir\\test.txt", 0o104755),
        (b"test.txt", 0o100640),
        (b"testemptydir", 0o42755),
    ]
    .into_iter()
    .fold(RAR4.to_vec(), |bytes, (name, mode)| {
        rar4_with_mode(bytes, name, mode)
    });
    let (tmp, result) = extract_rar(&bytes);
    result.unwrap();
    let dest = tmp.path().join("dest");
    let mode = |name: &str| fs::metadata(dest.join(name)).unwrap().permissions().mode();
    assert_eq!(mode("testdir/test.txt") & 0o7777, 0o755);
    assert_eq!(mode("test.txt") & 0o7777, 0o640);
    assert_eq!(mode("testemptydir") & 0o7777, 0o755);
    // The folder became read-only only after what is in it was written
    assert_eq!(mode("testdir") & 0o7777, 0o500);
    // Let the temporary folder be removed
    fs::set_permissions(dest.join("testdir"), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn rar4_fixture_unpacks_to_what_it_holds() {
    let (tmp, result) = extract_rar(RAR4);
    result.unwrap();
    let dest = tmp.path().join("dest");
    let text = "test text document\r\n";
    assert_eq!(fs::read_to_string(dest.join("test.txt")).unwrap(), text);
    assert_eq!(
        fs::read_to_string(dest.join("testdir/test.txt")).unwrap(),
        text
    );
    assert_eq!(
        fs::read_link(dest.join("testlink")).unwrap(),
        Path::new("test.txt")
    );
    assert!(dest.join("testemptydir").is_dir());
    assert_eq!(
        walkdir::WalkDir::new(&dest)
            .min_depth(1)
            .into_iter()
            .count(),
        5
    );
    // 2011-06-26 14:53 as WinRAR stored it, in the time zone it was made in
    let modified = fs::metadata(dest.join("test.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_309_099_980);
    let off = modified
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    assert!(off.as_secs() <= 24 * 3600, "{modified:?}");
}

#[test]
fn rar5_links_and_names_beyond_ascii_unpack() {
    use std::os::unix::fs::MetadataExt;

    let (tmp, result) = extract_rar(RAR5_LINKS);
    result.unwrap();
    let dest = tmp.path().join("dest");
    let file = dest.join("\u{1f44b}\u{1f30e}.txt");
    assert_eq!(fs::read_to_string(&file).unwrap(), "Hello, world!");
    let hard = dest.join("\u{24bd}\u{24d0}\u{24e1}\u{24d3} \u{24c1}\u{24d8}\u{24dd}\u{24da}.txt");
    let hard = fs::symlink_metadata(hard).unwrap();
    assert!(hard.is_file());
    assert_eq!(hard.ino(), fs::metadata(&file).unwrap().ino());
    let symbolic = fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|path| path.is_symlink())
        .unwrap();
    assert_eq!(
        fs::read_link(symbolic).unwrap(),
        Path::new("\u{1f44b}\u{1f30e}.txt")
    );
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 3);
}

#[test]
fn compressed_rar_fixtures_unpack_to_what_they_hold() {
    for (bytes, name, digest) in [
        (
            RAR4_COMPRESSED,
            "multi_lzss_blocks_test.txt",
            RAR4_COMPRESSED_SHA256,
        ),
        (RAR5, "test.bin", RAR5_SHA256),
        (RAR5_BLAKE2, "cebula.txt", RAR5_BLAKE2_SHA256),
    ] {
        let (tmp, result) = extract_rar(bytes);
        result.unwrap();
        let dest = tmp.path().join("dest");
        assert_eq!(sha256(&dest.join(name)), digest, "{name}");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    }
}

#[test]
fn compressed_rar_fixtures_pass_the_test() {
    passes("rar4.rar", RAR4_COMPRESSED);
    passes("rar5.rar", RAR5);
    passes("blake2.rar", RAR5_BLAKE2);
    // Told by what it holds, not by its name
    passes("misnamed.txt", RAR5);
}

#[test]
fn damaged_rar_fails() {
    // A header
    let (block, _) = rar4_header(RAR4, b"testlink");
    fails("header.rar", &flipped(RAR4, block + 8));
    // Compressed data, which no longer matches its checksum
    for at in [3_000, 9_000, 15_000] {
        fails("rar4.rar", &flipped(RAR4_COMPRESSED, at));
    }
    for (name, fixture) in [("rar5.rar", RAR5), ("blake2.rar", RAR5_BLAKE2)] {
        for at in (fixture.len() / 2..fixture.len() - 40).step_by(17) {
            let error = check(name, &flipped(fixture, at)).expect_err(name);
            // libarchive can also take damage for a feature it cannot read, so that is
            // incomplete; it never passes
            assert!(
                !error.to_string().contains("No damage was found"),
                "{name} with byte {at} flipped: {error}"
            );
        }
    }
    // Cut short before the last file is complete
    for fixture in [RAR4, RAR4_COMPRESSED, RAR5, RAR5_BLAKE2] {
        for len in [0, 7, 30, fixture.len() / 2, fixture.len() - 30] {
            fails("cut.rar", &fixture[..len]);
        }
    }
}

#[test]
fn damaged_rar_is_reported_when_unpacking() {
    let (_tmp, result) = extract_rar(&flipped(RAR4_COMPRESSED, 9_000));
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("is damaged or is not a valid RAR"),
        "{error}"
    );
    // libarchive itself reads this one as if it ended after testdir/test.txt
    let (block, _) = rar4_header(RAR4, b"testdir\\test.txt");
    let (tmp, result) = extract_rar(&RAR4[..block + 40]);
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("is damaged or is not a valid RAR"),
        "{error}"
    );
    assert_eq!(fs::read_dir(tmp.path().join("dest")).unwrap().count(), 0);
}

#[test]
fn cancelled_rar_unpack_reports_the_stop() {
    use crate::operation::reader::throttle::Throttle;
    require_libarchive();
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("archive.rar");
    fs::write(&archive, RAR4_COMPRESSED).unwrap();
    let dest = tmp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    // Held inside the one large file, until cancelled
    let held = Throttle::holding(&dest, 1);
    let controller = Controller::default();
    let unpacking = std::thread::spawn({
        let (dest, root, controller) = (dest.clone(), tmp.path().to_owned(), controller.clone());
        move || extract(&archive, &dest, &root, &None, &controller)
    });
    while held.checkpoints().load(std::sync::atomic::Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    controller.cancel();
    let error = unpacking.join().unwrap().unwrap_err().to_string();
    assert!(!error.contains("damaged"), "{error}");
    assert!(controller.is_cancelled());
    let written = fs::metadata(dest.join("multi_lzss_blocks_test.txt")).unwrap();
    assert!(written.len() < 20_131_111, "{written:?}");
}

#[test]
fn stored_files_that_libarchive_does_not_check_make_the_test_incomplete() {
    // libarchive compares the checksums of compressed files only
    assert_eq!(
        unchecked(RAR4),
        3,
        "test.txt, testlink and testdir/test.txt"
    );
    assert_eq!(unchecked(RAR5_ENCRYPTED), 2, "a.txt and c.txt");
    for compressed in [RAR4_COMPRESSED, RAR5, RAR5_BLAKE2] {
        assert_eq!(unchecked(compressed), 0);
    }
    let error = incomplete("rar4.rar", RAR4);
    assert!(error.contains("stored without compression"), "{error}");
    // Damage to such a file goes unseen, which is why it is not called intact
    let damaged = flipped(RAR4, position(RAR4, b"test text") + 2);
    let error = incomplete("rar4.rar", &damaged);
    assert!(error.contains("stored without compression"), "{error}");
}

#[test]
fn rar5_file_without_a_checksum_makes_the_test_incomplete() {
    let without = rar5_without_crc();
    assert_eq!(unchecked(&without), 1);
    let error = incomplete("unchecked.rar", &without);
    assert!(error.contains("carry no checksum"), "{error}");
    // The data is the same, and still unpacks
    let (tmp, result) = extract_rar(&without);
    result.unwrap();
    assert_eq!(sha256(&tmp.path().join("dest/test.bin")), RAR5_SHA256);
}

#[test]
fn encrypted_files_make_the_test_incomplete() {
    for (name, bytes) in [("rar4.rar", RAR4_ENCRYPTED), ("rar5.rar", RAR5_ENCRYPTED)] {
        let error = incomplete(name, bytes);
        // Fluent isolates the number and the name
        assert!(error.contains("2\u{2069} files in"), "{name}: {error}");
        assert!(
            error.contains("are encrypted and cannot be checked"),
            "{name}: {error}"
        );
    }
    // What is not encrypted is still checked: the header of c.txt
    let damaged = flipped(RAR5_ENCRYPTED, position(RAR5_ENCRYPTED, b"c.txt"));
    fails("mixed.rar", &damaged);
}

#[test]
fn encrypted_rar_is_not_unpacked_or_called_damaged() {
    for bytes in [RAR4_ENCRYPTED, RAR5_ENCRYPTED] {
        let (_tmp, result) = extract_rar(bytes);
        let error = result.unwrap_err();
        // libarchive cannot decrypt, so no password is asked for
        assert!(
            !matches!(
                error.kind,
                OperationErrorType::PasswordRequired | OperationErrorType::Damaged(_)
            ),
            "{error:?}"
        );
        let error = error.to_string();
        assert!(
            error.contains("encrypted RAR archives cannot be read"),
            "{error}"
        );
    }
}

/// A RAR 4 archive made with encrypted file names: the archive header carries the password flag
/// and everything after it is ciphertext, of which this has the salt and what reads as a header
/// that reaches beyond the end.
fn rar4_encrypted_names() -> Vec<u8> {
    let mut bytes = RAR4[..7].to_vec();
    let mut header = vec![0, 0, 0x73, 0x80, 0x00, 13, 0, 0, 0, 0, 0, 0, 0];
    let crc = crc32(&header[2..]) as u16;
    header[..2].copy_from_slice(&crc.to_le_bytes());
    bytes.extend(header);
    bytes.extend([0x5a; 8]);
    bytes.extend([0xff; 24]);
    bytes
}

/// A RAR 5 archive made with encrypted file names: the encryption header, then ciphertext that
/// reads as a header that reaches beyond the end.
fn rar5_encrypted_names() -> Vec<u8> {
    let mut bytes = RAR5[..8].to_vec();
    // The size of the header, then its type, flags, version, flags, the logarithm of the key
    // derivation count and the salt
    let mut header = vec![21, 4, 0, 0, 0, 15];
    header.extend([0x5a; 16]);
    bytes.extend(crc32(&header).to_le_bytes());
    bytes.extend(header);
    bytes.extend([0, 0, 0, 0, 0x7f]);
    bytes.extend([0xaa; 8]);
    bytes
}

#[test]
fn rar_with_encrypted_file_names_is_not_called_damaged() {
    for (name, bytes) in [
        ("rar4.rar", rar4_encrypted_names()),
        ("rar5.rar", rar5_encrypted_names()),
    ] {
        // The scan stops at the encryption instead of reading ciphertext as headers
        let scan = rar_unchecked_files(io::Cursor::new(&bytes), &Controller::default());
        assert!(rar_reports_encrypted(&scan.unwrap_err()), "{name}");

        let (tmp, result) = extract_rar(&bytes);
        let error = result.expect_err(name);
        assert!(
            !matches!(
                error.kind,
                OperationErrorType::PasswordRequired | OperationErrorType::Damaged(_)
            ),
            "{name}: {error:?}"
        );
        let error = error.to_string();
        assert!(
            error.contains("encrypted RAR archives cannot be read"),
            "{name}: {error}"
        );
        assert_eq!(fs::read_dir(tmp.path().join("dest")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "{name}");

        let error = check(name, &bytes).expect_err(name);
        assert!(
            !matches!(error.kind, OperationErrorType::Damaged(_)),
            "{name}: {error:?}"
        );
        assert!(
            error
                .to_string()
                .contains("encrypted RAR archives cannot be read"),
            "{name}: {error}"
        );
    }
}

#[test]
fn rar_cut_short_is_still_called_damaged_before_anything_is_written() {
    for (name, bytes) in [("rar4.rar", RAR4), ("rar5.rar", RAR5)] {
        let cut = &bytes[..bytes.len() - 20];
        let (tmp, result) = extract_rar(cut);
        let error = result.expect_err(name).to_string();
        assert!(
            error.contains("is damaged or is not a valid RAR"),
            "{name}: {error}"
        );
        assert_eq!(fs::read_dir(tmp.path().join("dest")).unwrap().count(), 0);
        fails(name, cut);
    }
}

/// Where each header of the RAR5 archive `bytes` starts, up to and including the end header.
fn rar5_headers(bytes: &[u8]) -> Vec<usize> {
    let mut at = 8;
    let mut headers = Vec::new();
    loop {
        headers.push(at);
        let mut fields = Rar5Fields(&bytes[at + 4..]);
        let size = fields.vint().unwrap() as usize;
        let end = bytes.len() - fields.0.len() + size;
        let mut fields = Rar5Fields(&fields.0[..size]);
        let kind = fields.vint().unwrap();
        let flags = fields.vint().unwrap();
        if kind == 5 {
            return headers;
        }
        if flags & 0x01 != 0 {
            fields.vint().unwrap();
        }
        let data = if flags & 0x02 != 0 {
            fields.vint().unwrap()
        } else {
            0
        };
        at = end + data as usize;
    }
}

#[test]
fn rar5_cut_between_two_headers_is_called_damaged() {
    // Three entries, so some of these cuts fall exactly between two files
    let headers = rar5_headers(RAR5_LINKS);
    assert!(headers.contains(&82), "{headers:?}");
    // Whole, it holds stored files, which is all that keeps it from passing
    let whole = incomplete("whole.rar", RAR5_LINKS);
    assert!(whole.contains("stored without compression"), "{whole}");
    for len in headers {
        let cut = &RAR5_LINKS[..len];
        let (tmp, result) = extract_rar(cut);
        let error = result.expect_err("cut.rar").to_string();
        assert!(
            error.contains("is damaged or is not a valid RAR"),
            "{len}: {error}"
        );
        assert_eq!(fs::read_dir(tmp.path().join("dest")).unwrap().count(), 0);
        fails("cut.rar", cut);
    }
}

#[test]
fn rar4_without_an_end_header_is_accepted() {
    // Cut after the first file, which looks like a complete archive from an old RAR
    let (tmp, result) = extract_rar(&RAR4[..90]);
    result.unwrap();
    assert_eq!(fs::read_dir(tmp.path().join("dest")).unwrap().count(), 1);
    let error = incomplete("rar4.rar", &RAR4[..90]);
    assert!(error.contains("stored without compression"), "{error}");
}

#[test]
fn hostile_rar_does_not_escape() {
    for (name, bytes) in [
        (
            "parent.rar",
            rar4_renamed(b"testdir\\test.txt", b"..\\x\\escaped.txt"),
        ),
        (
            "absolute.rar",
            rar4_renamed(b"testdir\\test.txt", b"/x/abs/escaped.t"),
        ),
    ] {
        let (tmp, result) = extract_rar(&bytes);
        let error = result.expect_err(name).to_string();
        assert!(
            error.contains("is damaged or is not a valid RAR"),
            "{name}: {error}"
        );
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "{name}");
        assert!(!Path::new("/x/abs").exists(), "{name}");
    }

    // A link that points out of the destination
    let mut bytes = RAR4.to_vec();
    let (block, size) = rar4_header(&bytes, b"testlink");
    let data = block + size;
    bytes[data..data + 8].copy_from_slice(b"../../xx");
    let crc = crc32(b"../../xx");
    bytes[block + 16..block + 20].copy_from_slice(&crc.to_le_bytes());
    rar4_seal(&mut bytes, block, size);
    let (tmp, result) = extract_rar(&bytes);
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("is damaged or is not a valid RAR"),
        "{error}"
    );
    assert!(fs::symlink_metadata(tmp.path().join("dest/testlink")).is_err());
}

#[test]
fn volumes_of_a_split_archive_are_told_apart() {
    // The starts of volumes made by WinRAR, from the tests of libarchive
    let hex = |text: &str| -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    };
    for volume in [
        // RAR 4, first volume
        "526172211a07005a6e7311010d00000000000000339474c2",
        // RAR5, first and last volume
        "526172211a070100550041cf0c01050801070101eff68080",
        "526172211a070100c223abb00d0105080307070101f0c680",
    ] {
        assert!(rar_is_volume(&hex(volume)), "{volume}");
    }
    for single in [
        RAR4,
        RAR4_COMPRESSED,
        RAR4_ENCRYPTED,
        RAR5,
        RAR5_BLAKE2,
        RAR5_ENCRYPTED,
    ] {
        assert!(!rar_is_volume(single));
    }
    // Too short to tell
    assert!(!rar_is_volume(&RAR5[..12]));

    let mut volume = RAR4.to_vec();
    volume[10] |= 1;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("split.part1.rar");
    fs::write(&path, &volume).unwrap();
    let error = verify(&path, &None, &Controller::default()).unwrap_err();
    assert!(!matches!(error.kind, OperationErrorType::Damaged(_)));
    assert!(
        error.to_string().contains("split into several files"),
        "{error}"
    );
    let dest = tmp.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let error = extract(&path, &dest, tmp.path(), &None, &Controller::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("split into several files"), "{error}");
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
}

#[test]
fn rar_is_offered_as_far_as_libarchive_reads_it() {
    require_libarchive();
    let tmp = tempfile::tempdir().unwrap();
    for mime in RAR_TYPES {
        let mime: Mime = mime.parse().unwrap();
        assert!(can_extract(&mime, None), "{mime}");
        assert!(can_verify(&mime, None), "{mime}");
    }
    // Told by what it holds when its name says nothing
    let unnamed = tmp.path().join("download");
    fs::write(&unnamed, RAR5).unwrap();
    let metadata = fs::metadata(&unnamed).unwrap();
    let octets: Mime = "application/octet-stream".parse().unwrap();
    assert!(can_extract(&octets, Some((&unnamed, &metadata))));
    // A comic book is RAR inside, but not an archive to the user
    let comic: Mime = "application/vnd.comicbook-rar".parse().unwrap();
    let book = tmp.path().join("book.cbr");
    fs::write(&book, RAR5).unwrap();
    let metadata = fs::metadata(&book).unwrap();
    assert!(!can_extract(&comic, Some((&book, &metadata))));
}
