use crate::fl;
use crate::libarchive;
use crate::mime_icon::{is_mime_subclass_of, mime_for_path};
use crate::operation::destination::{self, FirstError, Recorded, Stage};
use crate::operation::{
    ARCHIVE_CHUNK, Controlled, Controller, OpReader, OperationError, OperationErrorType,
    SYNC_BATCH, checkpoint, report_all_done,
};
use astrofarer_core::progress::ProgressSnapshot;
use jiff::Zoned;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use mime_guess::Mime;
use rustc_hash::FxHashMap;
use sevenz_rust2::{ArchiveEntry, ArchiveReader, Error as SevenZError, Password};
use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};
use zip::result::ZipError;

pub const SUPPORTED_ARCHIVE_TYPES: &[&str] = &[
    "application/gzip",
    "application/x-compressed-tar",
    "application/x-tar",
    "application/x-zstd-compressed-tar",
    "application/x-7z-compressed",
    "application/zip",
    // Read only when the system has libarchive; see `can_extract`
    "application/vnd.rar",
    "application/x-rar",
    "application/x-rar-compressed",
    #[cfg(feature = "bzip2")]
    "application/x-bzip",
    #[cfg(feature = "bzip2")]
    "application/x-bzip-compressed-tar",
    #[cfg(feature = "bzip2")]
    "application/x-bzip2",
    #[cfg(feature = "bzip2")]
    "application/x-bzip2-compressed-tar",
    #[cfg(feature = "lzma-rust2")]
    "application/x-xz",
    #[cfg(feature = "lzma-rust2")]
    "application/x-xz-compressed-tar",
];

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    ".7z",
    ".rar",
    ".tar.bz2",
    ".tar.gz",
    ".tar.lzma",
    ".tar.xz",
    ".tar.zst",
    ".tgz",
    ".tzst",
    ".tar",
    ".zip",
];

/// The reported types of RAR archives.
const RAR_TYPES: &[&str] = &[
    "application/vnd.rar",
    "application/x-rar",
    "application/x-rar-compressed",
];

/// Archive format told by the first bytes of a file, whatever its name claims.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Content {
    Zip,
    Gzip,
    SevenZ,
    /// RAR 1.5 to 4, or RAR5.
    Rar,
}

impl Content {
    /// `None` for anything else, including what cannot be read.
    fn of(path: &Path) -> Option<Self> {
        Self::from_head(&head(path)?)
    }

    fn from_head(head: &[u8]) -> Option<Self> {
        match head {
            // The first entry of a ZIP, or the end record of an empty one
            [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] => Some(Self::Zip),
            [0x1f, 0x8b, ..] => Some(Self::Gzip),
            [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, ..] => Some(Self::SevenZ),
            [b'R', b'a', b'r', b'!', 0x1a, 0x07, 0x00, ..]
            | [b'R', b'a', b'r', b'!', 0x1a, 0x07, 0x01, 0x00, ..] => Some(Self::Rar),
            _ => None,
        }
    }

    const fn mime_type(self) -> &'static str {
        match self {
            Self::Zip => "application/zip",
            Self::Gzip => "application/gzip",
            Self::SevenZ => "application/x-7z-compressed",
            Self::Rar => "application/vnd.rar",
        }
    }
}

/// The bytes of a regular file that tell its [`Content`].
fn head(path: &Path) -> Option<Vec<u8>> {
    // Opening a pipe or a device could block
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut head = Vec::with_capacity(38);
    fs::File::open(path)
        .ok()?
        .take(38)
        .read_to_end(&mut head)
        .ok()?;
    Some(head)
}

/// Whether the content of `path` is an archive to the user. Documents built on ZIP that name
/// their own type in a first entry, such as OpenDocument and EPUB, are not.
///
/// The view asks on every redraw, so a file is read again only once it has changed.
fn holds_archive(path: &Path, metadata: &fs::Metadata) -> bool {
    type Seen = (Option<SystemTime>, u64, bool);
    static CACHE: LazyLock<Mutex<FxHashMap<PathBuf, Seen>>> = LazyLock::new(Default::default);

    let (modified, len) = (metadata.modified().ok(), metadata.len());
    let mut cache = CACHE.lock().unwrap();
    match cache.get(path) {
        Some(&(m, l, archive)) if (m, l) == (modified, len) => archive,
        _ => {
            let archive = head(path).is_some_and(|head| match Content::from_head(&head) {
                // Only a ZIP can name its own type in the first entry
                Some(Content::Zip) => head.get(30..38) != Some(b"mimetype"),
                Some(Content::Rar) => libarchive::available(),
                other => other.is_some(),
            });
            cache.insert(path.to_path_buf(), (modified, len, archive));
            archive
        }
    }
}

/// Whether to offer extraction of a file reported as `mime`. `file` is read if the type alone
/// does not tell; pass `None` when reading it could be slow.
pub fn can_extract(mime: &Mime, file: Option<(&Path, &fs::Metadata)>) -> bool {
    if RAR_TYPES.contains(&mime.essence_str()) {
        return libarchive::available();
    }
    if SUPPORTED_ARCHIVE_TYPES.iter().any(|t| *mime == *t) {
        return true;
    }
    // Documents and packages built on ZIP, gzip or RAR, such as comic books, are reported
    // correctly and are not archives to the user.
    let container = [Content::Zip, Content::Gzip, Content::Rar]
        .iter()
        .any(|content| {
            content
                .mime_type()
                .parse()
                .is_ok_and(|base| is_mime_subclass_of(mime, &base))
        });
    !container && file.is_some_and(|(path, metadata)| holds_archive(path, metadata))
}

/// Whether to offer [`verify`] for a file reported as `mime`; see [`can_extract`].
pub fn can_verify(mime: &Mime, file: Option<(&Path, &fs::Metadata)>) -> bool {
    match mime.essence_str() {
        "application/zip"
        | "application/gzip"
        | "application/x-compressed-tar"
        | "application/x-zstd-compressed-tar"
        | "application/x-7z-compressed" => true,
        rar if RAR_TYPES.contains(&rar) => libarchive::available(),
        // The other supported formats cannot be checked
        other => !SUPPORTED_ARCHIVE_TYPES.contains(&other) && can_extract(mime, file),
    }
}

/// The format of the archive at `path`. The content decides over the reported type, which follows
/// the name and can be wrong.
fn archive_type(path: &Path) -> String {
    Content::of(path).map_or_else(
        || mime_for_path(path, None, false).essence_str().to_owned(),
        |content| content.mime_type().to_owned(),
    )
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Unpacks the archive at `path` into the empty folder `new_dir`. A failure to write there is
/// reported as one of `destination`, the folder the user chose.
pub fn extract(
    path: &Path,
    new_dir: &Path,
    destination: &Path,
    password: &Option<String>,
    controller: &Controller,
) -> Result<(), OperationError> {
    let password = password.as_deref();
    let name = || display_name(path);
    // Tells errors of reading the archive from errors of writing what it holds
    let source = FirstError::default();
    let open = || {
        OpReader::new(path, controller.clone())
            .map(|reader| io::BufReader::new(Recorded::new(reader, source.clone())))
            .map_err(|e| OperationError::from_err(e, controller))
    };
    let unpack = |reader: &mut dyn Read, other: &dyn Fn(io::Error) -> OperationError| {
        unpack_tar(reader, new_dir, controller).map_err(|e| {
            write_failure(&e, &source, destination, controller).unwrap_or_else(|| other(e))
        })
    };
    let plain = |e: io::Error| OperationError::from_err(e, controller);
    match archive_type(path).as_str() {
        "application/gzip" | "application/x-compressed-tar" => {
            let invalid = || fl!("extract-invalid-gzip-tar", name = name());
            // Look at the first header before anything is created in the destination
            check_gzip_tar(path).map_err(|e| read_error(e, invalid, controller))?;
            let mut reader = GzipMembers::new(open()?);
            unpack(&mut reader, &|e| read_error(e, invalid, controller))
        }
        "application/x-zstd-compressed-tar" => {
            let invalid = || fl!("extract-invalid-zstd-tar", name = name());
            // Look at the first header before anything is created in the destination
            check_zstd_tar(path).map_err(|e| read_error(e, invalid, controller))?;
            let mut reader =
                zstd_decoder(open()?).map_err(|e| read_error(e, invalid, controller))?;
            unpack(&mut reader, &|e| read_error(e, invalid, controller))
        }
        "application/x-tar" => unpack(&mut open()?, &plain),
        "application/zip" => {
            let invalid = || fl!("extract-invalid-zip", name = name());
            let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
            // Listing a large archive reads a lot, so that can be cancelled too
            let file = Recorded::new(Controlled::new(file, controller.clone()), source.clone());
            let mut archive = zip::ZipArchive::new(io::BufReader::new(file))
                .map_err(|e| zip_error(e, invalid, controller))?;
            zip_extract(&mut archive, new_dir, password, controller.clone()).map_err(|e| match e {
                ZipError::Io(ref cause)
                    if let Some(error) = write_failure(cause, &source, destination, controller) =>
                {
                    error
                }
                ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED)
                | ZipError::InvalidPassword => {
                    OperationError::from_kind(OperationErrorType::PasswordRequired, controller)
                }
                // A wrong password can also look like damage, so then the cause is kept
                ZipError::Io(e) if password.is_none() => read_error(e, invalid, controller),
                _ => OperationError::from_err(e, controller),
            })
        }
        "application/x-7z-compressed" => {
            let invalid = || fl!("extract-invalid-7z", name = name());
            let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
            let file = Recorded::new(Controlled::new(file, controller.clone()), source.clone());
            let encrypted = Cell::new(false);
            sevenz_extract(
                io::BufReader::new(file),
                password,
                &encrypted,
                new_dir,
                controller,
            )
            .map_err(|e| match e {
                SevenZError::Io(ref cause, _)
                    if let Some(error) = write_failure(cause, &source, destination, controller) =>
                {
                    error
                }
                e => sevenz_error(
                    e,
                    invalid,
                    &name(),
                    password.is_some() && encrypted.get(),
                    controller,
                ),
            })
        }
        rar if RAR_TYPES.contains(&rar) => {
            let invalid = || fl!("extract-invalid-rar", name = name());
            if let Some(limit) = rar_limit(path, controller)? {
                return Err(OperationError::from_err(limit, controller));
            }
            // libarchive does not notice when the last entries are cut off, so the headers are
            // followed to the end first
            let file = fs::File::open(path).map_err(plain)?;
            match rar_unchecked_files(Controlled::new(file, controller.clone()), controller) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err(read_error(e, invalid, controller));
                }
                Err(e) if controller.is_cancelled() || system_cause(&e).is_some() => {
                    return Err(plain(e));
                }
                _ => {}
            }
            let reader = Recorded::new(
                OpReader::new(path, controller.clone()).map_err(plain)?,
                source.clone(),
            );
            rar_extract(reader, new_dir, controller).map_err(|e| {
                write_failure(&e, &source, destination, controller)
                    .unwrap_or_else(|| rar_error(e, invalid, &name(), controller))
            })
        }
        #[cfg(feature = "bzip2")]
        "application/x-bzip"
        | "application/x-bzip-compressed-tar"
        | "application/x-bzip2"
        | "application/x-bzip2-compressed-tar" => {
            // Parallel compressors join several streams
            unpack(&mut BzipStreams::new(open()?), &plain)
        }
        #[cfg(feature = "lzma-rust2")]
        "application/x-xz" | "application/x-xz-compressed-tar" => {
            unpack(&mut lzma_rust2::XzReader::new(open()?, true), &plain)
        }
        _ => Err(OperationError::from_err(
            fl!("extract-unsupported", name = name()),
            controller,
        )),
    }
}

/// Reads the ZIP, 7z, RAR or compressed TAR at `path` to its end, checking every entry and the
/// checksums the format carries. An archive with entries that could not be checked fails without
/// being called damaged, which reports the test as incomplete. Nothing is written anywhere, so it can simply be run again after
/// it was stopped.
pub fn verify(
    path: &Path,
    password: &Option<String>,
    controller: &Controller,
) -> Result<(), OperationError> {
    let name = || display_name(path);
    let unsupported =
        || OperationError::from_err(fl!("test-unsupported", name = name()), controller);
    // Set where an error is explained as damage, which no other error may be taken for
    let damaged = Cell::new(false);
    let found_damage = |message: String| {
        damaged.set(true);
        message
    };
    // Opening a pipe or a device could block
    if !fs::metadata(path)
        .map_err(|e| OperationError::from_err(e, controller))?
        .is_file()
    {
        return Err(unsupported());
    }
    let result = match archive_type(path).as_str() {
        "application/gzip" | "application/x-compressed-tar" => {
            let invalid = || found_damage(fl!("extract-invalid-gzip-tar", name = name()));
            // gzip also compresses single files, and those cannot be tested
            let named_tar = mime_for_path(path, None, false) == "application/x-compressed-tar";
            match verify_gzip_tar(path, controller) {
                Ok(0) if !named_tar => Err(unsupported()),
                Ok(_) => Ok(()),
                Err(_) if !named_tar && is_other_gzip(path, controller) => Err(unsupported()),
                Err(e) => Err(read_error(e, invalid, controller)),
            }
        }
        "application/x-zstd-compressed-tar" => {
            let invalid = || found_damage(fl!("extract-invalid-zstd-tar", name = name()));
            open_zstd(path, controller)
                .and_then(|reader| verify_tar(reader, controller))
                .map(drop)
                .map_err(|e| read_error(e, invalid, controller))
        }
        "application/zip" => {
            let invalid = || found_damage(fl!("extract-invalid-zip", name = name()));
            verify_zip(path, password.as_deref(), invalid, controller)
        }
        "application/x-7z-compressed" => {
            let invalid = || found_damage(fl!("extract-invalid-7z", name = name()));
            verify_7z(path, password.as_deref(), invalid, controller)
        }
        rar if RAR_TYPES.contains(&rar) => {
            let invalid = || found_damage(fl!("extract-invalid-rar", name = name()));
            verify_rar(path, invalid, controller)
        }
        _ => Err(unsupported()),
    };
    result.map_err(|error| {
        if damaged.get() {
            OperationError {
                kind: OperationErrorType::Damaged(error.to_string()),
            }
        } else {
            error
        }
    })?;
    // A check that was cancelled must not report that the archive passed
    checkpoint(controller)
}

/// Whether `path` is an intact gzip file that does not even start like a TAR.
fn is_other_gzip(path: &Path, controller: &Controller) -> bool {
    let read_all = || -> io::Result<u64> {
        let file = io::BufReader::new(fs::File::open(path)?);
        let mut reader = GzipMembers::new(file);
        consume(&mut reader, &mut vec![0; ARCHIVE_CHUNK], controller, |_| {})
    };
    check_gzip_tar(path).is_err() && read_all().is_ok()
}

fn verify_zip(
    path: &Path,
    password: Option<&str>,
    invalid: impl Fn() -> String,
    controller: &Controller,
) -> Result<(), OperationError> {
    let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
    let file = io::BufReader::new(Controlled::new(file, controller.clone()));
    let mut archive = zip::ZipArchive::new(file).map_err(|e| zip_error(e, &invalid, controller))?;
    let mut encrypted = false;
    check_zip(&mut archive, password, &mut encrypted, controller).map_err(|e| match e {
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) | ZipError::InvalidPassword => {
            OperationError::from_kind(OperationErrorType::PasswordRequired, controller)
        }
        // A compression method that is not built in says nothing about damage
        ZipError::Io(ref cause) if cause.kind() == io::ErrorKind::Unsupported => {
            let message = fl!("test-unsupported", name = display_name(path));
            OperationError::from_err(message, controller)
        }
        // A wrong password can also look like damage, so then neither is claimed
        ZipError::Io(ref cause)
            if encrypted
                && password.is_some()
                && !controller.is_cancelled()
                && system_cause(cause).is_none() =>
        {
            log::warn!("encrypted entry failed: {e:?}");
            OperationError::from_err(fl!("test-password-or-damage"), controller)
        }
        e => zip_error(e, &invalid, controller),
    })
}

/// Explains an error met while reading a ZIP archive.
fn zip_error(
    error: ZipError,
    invalid: impl FnOnce() -> String,
    controller: &Controller,
) -> OperationError {
    match error {
        // A read refused by a cancellation can look like a missing record
        ZipError::InvalidArchive(_) if !controller.is_cancelled() => {
            log::warn!("invalid archive: {error:?}");
            OperationError::from_err(invalid(), controller)
        }
        ZipError::Io(e) => read_error(e, invalid, controller),
        _ => OperationError::from_err(error, controller),
    }
}

fn check_zip<R: io::Read + io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    password: Option<&str>,
    // Set to whether the entry being read is encrypted
    encrypted: &mut bool,
    controller: &Controller,
) -> zip::result::ZipResult<()> {
    // The header in front of each entry has to agree with the list at the end. This also finds
    // entries that a damaged list leaves out, or hides behind another one of the same name.
    archive.validate_header_consistency()?;

    let total_files = archive.len();
    let mut total_bytes = 0u64;
    for i in 0..total_files {
        total_bytes = total_bytes.saturating_add(archive.by_index_data(i)?.size());
    }
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let mut bytes_before = 0u64;
    for i in 0..total_files {
        checkpoint(controller).map_err(io::Error::other)?;
        *encrypted = archive.by_index_data(i)?.encrypted();
        let mut entry = match password {
            None => archive.by_index(i),
            Some(password) => archive.by_index_decrypt(i, password.as_bytes()),
        }?;
        let size = entry.size();
        // The entry fails at its end if its CRC or authentication code does not match
        let read = consume(&mut entry, &mut buffer, controller, |read| {
            let bytes_done = bytes_before.saturating_add(read.min(size));
            controller.set_progress(bytes_done as f32 / total_bytes.max(1) as f32);
            controller.update_snapshot(|snapshot| {
                snapshot.bytes_done = bytes_done;
                snapshot.total_bytes = Some(total_bytes);
                snapshot.files_done = i as u64;
                snapshot.total_files = Some(total_files as u64);
            });
        })?;
        // AES entries can lack a CRC, so the listed size is compared too
        if read != size {
            return Err(ZipError::InvalidArchive(
                "Entry is shorter than listed".into(),
            ));
        }
        bytes_before = bytes_before.saturating_add(size);
    }
    Ok(())
}

/// Reads every entry of the gzip-compressed TAR at `path`, and then the rest of the file. TAR
/// checks only its headers; the data is covered by the checksum that ends each gzip member.
/// Returns the number of entries.
fn verify_gzip_tar(path: &Path, controller: &Controller) -> io::Result<u64> {
    let file = io::BufReader::new(OpReader::new(path, controller.clone())?);
    verify_tar(GzipMembers::new(file), controller)
}

/// The decompressed stream of the zstd file at `path`. A frame that ends early is an error, and
/// so is a frame whose checksum does not match.
fn open_zstd(path: &Path, controller: &Controller) -> io::Result<impl Read> {
    zstd_decoder(io::BufReader::new(OpReader::new(path, controller.clone())?))
}

/// Decompresses `reader`. An empty file is no zstd stream, though the decoder would read it as an
/// empty one.
fn zstd_decoder<R: BufRead>(mut reader: R) -> io::Result<impl Read> {
    if reader.fill_buf()?.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    zstd::stream::read::Decoder::with_buffer(reader)
}

/// Reads every entry of the TAR in `reader`, and then the rest of the stream, which is where a
/// compressed stream keeps its checksum. Returns the number of entries.
fn verify_tar(reader: impl Read, controller: &Controller) -> io::Result<u64> {
    // The checks for cancellation are on the unpacked side, as in `unpack_tar`
    let reader = Controlled::new(reader, controller.clone());
    let mut archive = tar::Archive::new(reader);
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let mut entries = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        entries += 1;
        let size = entry.size();
        if consume(&mut entry, &mut buffer, controller, |_| {})? != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    consume(&mut archive.into_inner(), &mut buffer, controller, |_| {})?;
    Ok(entries)
}

/// Reads `reader` to its end in bounded pieces, telling `report` how much was read so far.
fn consume(
    reader: &mut impl Read,
    buffer: &mut [u8],
    controller: &Controller,
    report: impl Fn(u64),
) -> io::Result<u64> {
    let mut done = 0u64;
    loop {
        // Holes of a sparse TAR entry are made up without reading anything
        checkpoint(controller).map_err(io::Error::other)?;
        match reader.read(buffer) {
            Ok(0) => return Ok(done),
            Ok(count) => {
                done += count as u64;
                report(done);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// One part of compressed data that parallel compressors join: a gzip member or a bzip2 stream.
/// Each part ends with its own checksum.
trait Part: Read + Sized {
    /// The first byte of every part.
    const MAGIC: u8;
    type Inner: BufRead;
    fn start(reader: Self::Inner) -> Self;
    /// What follows the part, once it has been read to its end.
    fn into_inner(self) -> Self::Inner;
}

impl<R: BufRead> Part for flate2::bufread::GzDecoder<R> {
    const MAGIC: u8 = 0x1f;
    type Inner = R;
    fn start(reader: R) -> Self {
        Self::new(reader)
    }
    fn into_inner(self) -> R {
        Self::into_inner(self)
    }
}

#[cfg(feature = "bzip2")]
impl<R: BufRead> Part for bzip2::bufread::BzDecoder<R> {
    const MAGIC: u8 = b'B';
    type Inner = R;
    fn start(reader: R) -> Self {
        Self::new(reader)
    }
    fn into_inner(self) -> R {
        Self::into_inner(self)
    }
}

/// Decompresses every part of the data, which checks the checksum of each. Zeros after the last
/// part are padding; anything else there is damage.
struct Parts<D>(Option<D>);

type GzipMembers<R> = Parts<flate2::bufread::GzDecoder<R>>;
#[cfg(feature = "bzip2")]
type BzipStreams<R> = Parts<bzip2::bufread::BzDecoder<R>>;

impl<D: Part> Parts<D> {
    fn new(reader: D::Inner) -> Self {
        Self(Some(D::start(reader)))
    }
}

impl<D: Part> Read for Parts<D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(part) = &mut self.0 {
            let count = part.read(buf)?;
            if count > 0 || buf.is_empty() {
                return Ok(count);
            }
            let Some(mut rest) = self.0.take().map(D::into_inner) else {
                break;
            };
            if rest.fill_buf()?.first() == Some(&D::MAGIC) {
                *self = Self::new(rest);
                continue;
            }
            loop {
                let padding = rest.fill_buf()?;
                if padding.is_empty() {
                    break;
                }
                if padding.iter().any(|&byte| byte != 0) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "data after the end of the compressed stream",
                    ));
                }
                let len = padding.len();
                rest.consume(len);
            }
        }
        Ok(0)
    }
}

/// Unpacks the TAR from `reader` into `directory` and then reads to the end. A compressed stream
/// keeps its checksum there, after the last entry, and only that tells whether the data is intact.
///
/// The checks for cancellation are on the unpacked side, as a little compressed input can hold a
/// very large file.
fn unpack_tar(reader: impl Read, directory: &Path, controller: &Controller) -> io::Result<()> {
    let mut archive = tar::Archive::new(Controlled::new(reader, controller.clone()));
    archive.unpack(directory)?;
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

/// Fails unless `path` starts like a gzip-compressed TAR.
fn check_gzip_tar(path: &Path) -> io::Result<()> {
    let file = fs::File::open(path)?;
    let mut archive = tar::Archive::new(GzipMembers::new(io::BufReader::new(file)));
    archive.entries()?.next().transpose()?;
    Ok(())
}

/// Fails unless `path` starts like a zstd-compressed TAR.
fn check_zstd_tar(path: &Path) -> io::Result<()> {
    let file = io::BufReader::new(fs::File::open(path)?);
    let mut archive = tar::Archive::new(zstd_decoder(file)?);
    archive.entries()?.next().transpose()?;
    Ok(())
}

/// Explains with `invalid` an error caused by what the archive holds. Errors of the system, such
/// as a full disk, and a stopped operation keep their own message.
fn read_error(
    error: io::Error,
    invalid: impl FnOnce() -> String,
    controller: &Controller,
) -> OperationError {
    if controller.is_cancelled() || controller.is_failed() || system_cause(&error).is_some() {
        return OperationError::from_err(error, controller);
    }
    log::warn!("invalid archive: {error:?}");
    OperationError::from_err(invalid(), controller)
}

/// What the operating system reported, if `error` came from it, possibly wrapped by an archive
/// library.
fn system_cause(error: &io::Error) -> Option<&io::Error> {
    if error.raw_os_error().is_some() {
        return Some(error);
    }
    let mut cause = error
        .get_ref()
        .map(|e| e as &(dyn std::error::Error + 'static));
    while let Some(e) = cause {
        if let Some(e) = e.downcast_ref::<io::Error>() {
            return system_cause(e);
        }
        cause = e.source();
    }
    None
}

/// The failure to report if `error`, met while unpacking, is one of the destination: the system
/// reported it, and reading the archive did not fail.
fn write_failure(
    error: &io::Error,
    source: &FirstError,
    destination: &Path,
    controller: &Controller,
) -> Option<OperationError> {
    if controller.is_cancelled() || source.get().is_some() {
        return None;
    }
    let cause = system_cause(error)?;
    let stage = if error.get_ref().is_some_and(|e| e.is::<Unsaved>()) {
        Stage::Save
    } else {
        Stage::Write
    };
    Some(stage.error(destination, cause, controller))
}

/// An error from flushing an unpacked file to storage.
#[derive(Debug)]
struct Unsaved(io::Error);

impl std::fmt::Display for Unsaved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Unsaved {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Flushes `file`, which is in or below `directory`, to storage.
fn save(file: &fs::File, directory: &Path) -> io::Result<()> {
    destination::reach(Stage::Save, directory)
        .and_then(|()| file.sync_all())
        .map_err(|e| io::Error::other(Unsaved(e)))
}

/// Upper bound for a symlink target stored in an archive (Linux PATH_MAX).
const MAX_SYMLINK_TARGET_LEN: u64 = 4096;

/// Fails if any existing component of `directory/relative` is a symlink.
fn ensure_no_symlink_components(directory: &Path, relative: &Path) -> Result<(), ZipError> {
    let mut current = directory.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ZipError::InvalidArchive(
                    "Entry path passes through a symlink".into(),
                ));
            }
            Ok(_) => {}
            // Nothing below a missing component exists yet
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// Fails if a symlink at `link` (relative to the destination) pointing to
/// `target` could resolve outside of the destination.
fn ensure_symlink_target_inside(link: &Path, target: &[u8]) -> Result<(), ZipError> {
    use std::path::Component;

    #[cfg(unix)]
    let target = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(target))
    };
    #[cfg(not(unix))]
    let target = Path::new(
        std::str::from_utf8(target)
            .map_err(|_| ZipError::InvalidArchive("Invalid UTF-8 as symlink target".into()))?,
    );

    let escapes = || ZipError::InvalidArchive("Symlink target outside of destination".into());
    // Depth of the directory containing the link below the destination
    let mut depth = link.components().count().saturating_sub(1);
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => depth = depth.checked_sub(1).ok_or_else(escapes)?,
            Component::RootDir | Component::Prefix(_) => return Err(escapes()),
        }
    }
    Ok(())
}

/// Creates `outpath` and its parents, and keeps them writable until everything is unpacked.
fn make_writable_dir_all<T: AsRef<Path>>(
    outpath: T,
    target_dirs: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    let path = outpath.as_ref();
    if !path.exists() {
        fs::create_dir_all(path)?;
    }
    if !target_dirs.contains(path) {
        target_dirs.insert(path.to_path_buf());
    }

    #[cfg(unix)]
    {
        // Dirs must be writable until all normal files are extracted
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            path,
            fs::Permissions::from_mode(0o700 | fs::metadata(path)?.permissions().mode()),
        )?;
    }
    Ok(())
}

// From https://docs.rs/zip/latest/zip/read/struct.ZipArchive.html#method.extract, with cancellation and progress added
fn zip_extract<R: io::Read + io::Seek, P: AsRef<Path>>(
    archive: &mut zip::ZipArchive<R>,
    directory: P,
    password: Option<&str>,
    controller: Controller,
) -> zip::result::ZipResult<()> {
    use std::ffi::OsString;
    use std::fs;
    use zip::result::ZipError;

    let check = || checkpoint(&controller).map_err(io::Error::other);
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let total_files = archive.len();
    // Declared sizes of the entries, as the archive lists them. Unknown if any cannot be read.
    let mut total_bytes = Some(0u64);
    for i in 0..total_files {
        check()?;
        total_bytes = total_bytes
            .zip(archive.by_index_raw(i).ok())
            .map(|(sum, entry)| sum.saturating_add(entry.size()));
        if total_bytes.is_none() {
            break;
        }
    }
    // Bytes of the entries before the current one
    let mut bytes_before = 0u64;
    let mut dirty_fds = Vec::with_capacity(SYNC_BATCH);
    let mut target_dirs = HashSet::new();
    #[cfg(unix)]
    let mut files_by_unix_mode = Vec::with_capacity(total_files);
    let mut files_by_last_modified = Vec::with_capacity(total_files);

    for i in 0..total_files {
        check()?;

        controller.set_progress(i as f32 / total_files as f32);

        let mut file = match password {
            None => archive.by_index(i),
            Some(pwd) => archive.by_index_decrypt(i, pwd.as_bytes()),
        }?;

        let filepath = file
            .enclosed_name()
            .ok_or(ZipError::InvalidArchive("Invalid file path".into()))?;

        let outpath = directory.as_ref().join(&filepath);

        let entry_size = file.size();
        let entry_start = bytes_before;
        bytes_before = bytes_before.saturating_add(entry_size);
        let report = |bytes_done: u64| {
            controller.set_snapshot(ProgressSnapshot {
                bytes_done: if total_bytes.is_some() { bytes_done } else { 0 },
                total_bytes,
                files_done: i as u64,
                total_files: Some(total_files as u64),
                current_path: Some(outpath.clone()),
            });
        };
        report(entry_start);

        // Never write through a symlink, whether it came from this archive or
        // already existed: it could lead outside of the destination.
        ensure_no_symlink_components(directory.as_ref(), &filepath)?;

        if (file.is_dir() || file.is_symlink())
            && let Some(last_modified) = file.last_modified()
        {
            files_by_last_modified.push((outpath.clone(), last_modified, file.is_symlink()));
        }

        if file.is_dir() {
            make_writable_dir_all(&outpath, &mut target_dirs)?;

            #[cfg(unix)]
            if let Some(mode) = file.unix_mode() {
                files_by_unix_mode.push((outpath, mode));
            }
            continue;
        }

        if let Some(parent) = outpath.parent() {
            make_writable_dir_all(parent, &mut target_dirs)?;
        }

        if file.is_symlink() && (cfg!(unix) || cfg!(windows)) {
            // The declared size is untrusted: bound it before allocating anything
            if file.size() > MAX_SYMLINK_TARGET_LEN {
                return Err(ZipError::InvalidArchive("Symlink target too long".into()));
            }
            let mut target = Vec::with_capacity(file.size() as usize);
            (&mut file)
                .take(MAX_SYMLINK_TARGET_LEN + 1)
                .read_to_end(&mut target)?;
            if target.len() as u64 > MAX_SYMLINK_TARGET_LEN {
                return Err(ZipError::InvalidArchive("Symlink target too long".into()));
            }
            ensure_symlink_target_inside(&filepath, &target)?;
            // File no longer needed, drop to allow reading target on windows
            drop(file);

            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                let target = OsString::from_vec(target);
                std::os::unix::fs::symlink(&target, outpath.as_path())?;
            }
            #[cfg(windows)]
            {
                let Ok(target) = String::from_utf8(target) else {
                    return Err(ZipError::InvalidArchive(
                        "Invalid UTF-8 as symlink target".into(),
                    ));
                };
                let target_is_dir_from_archive = match password {
                    None => archive.by_name(&target),
                    Some(pwd) => archive.by_name_decrypt(&target, pwd.as_bytes()),
                }
                .map_or(false, |x| x.is_dir());
                let target_path = directory.as_ref().join(OsString::from(target.to_string()));
                let target_is_dir = if target_is_dir_from_archive {
                    true
                } else if let Ok(meta) = std::fs::metadata(&target_path) {
                    meta.is_dir()
                } else {
                    false
                };
                if target_is_dir {
                    std::os::windows::fs::symlink_dir(target_path, outpath.as_path())?;
                } else {
                    std::os::windows::fs::symlink_file(target_path, outpath.as_path())?;
                }
            }

            continue;
        }

        let total = file.size();
        let mut outfile = fs::File::create(&outpath)?;
        let mut current = 0;
        loop {
            check()?;

            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            destination::reach(Stage::Write, &outpath)?;
            outfile.write_all(&buffer[..count])?;
            current += count as u64;

            if current < total {
                let file_progress = current as f32 / total as f32;
                let total_progress = (i as f32 + file_progress) / total_files as f32;
                controller.set_progress(total_progress);
            }
            report(entry_start.saturating_add(current.min(entry_size)));
        }

        #[cfg(unix)]
        if let Some(mode) = file.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            outfile.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        if let Some(modified) = file.last_modified().and_then(zip_date_time_to_system_time) {
            outfile.set_modified(modified)?;
        }

        dirty_fds.push(outfile);
        if dirty_fds.len() >= SYNC_BATCH {
            for fd in dirty_fds.drain(..) {
                save(&fd, directory.as_ref())?;
            }
        }
    }
    report_all_done(&controller);
    #[cfg(unix)]
    {
        use std::cmp::Reverse;
        use std::os::unix::fs::PermissionsExt;

        if files_by_unix_mode.len() > 1 {
            // Ensure we update children's permissions before making a parent unwritable
            files_by_unix_mode.sort_by_key(|(path, _)| Reverse(path.components().count()));
        }
        for (path, mode) in files_by_unix_mode {
            check()?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
    }

    for (path, last_modified, is_symlink) in files_by_last_modified {
        check()?;
        if let Some(modified) = zip_date_time_to_system_time(last_modified) {
            let file_time = filetime::FileTime::from_system_time(modified);
            if is_symlink {
                // Do not follow the link when setting its time
                filetime::set_symlink_file_times(&path, file_time, file_time)?;
            } else {
                filetime::set_file_mtime(&path, file_time)?;
            }
        }
    }

    for fd in dirty_fds {
        check()?;
        save(&fd, directory.as_ref())?;
    }
    for dir in target_dirs {
        check()?;
        save(&fs::File::open(dir)?, directory.as_ref())?;
    }

    Ok(())
}

/// The most memory, in KiB, that reading a 7z archive may ask for to hold a dictionary or a
/// header. A damaged or hostile archive can name any size.
const SEVENZ_MEMORY_LIMIT_KB: usize = 1 << 20;

/// Set in the attributes of a 7z entry that carries a Unix mode in their upper half.
const SEVENZ_UNIX_EXTENSION: u32 = 0x8000;

/// Opens the 7z archive in `source`. `encrypted` is set to whether any entry is encrypted.
fn open_7z<R: Read + io::Seek>(
    source: R,
    password: Option<&str>,
    encrypted: &Cell<bool>,
) -> Result<ArchiveReader<R>, SevenZError> {
    let password = password.map_or_else(Password::empty, Password::new);
    let reader = ArchiveReader::new_with_memory_limit(source, password, SEVENZ_MEMORY_LIMIT_KB)?;
    let archive = reader.archive();
    encrypted.set((0..archive.files.len()).any(|i| archive.is_file_encrypted(i)));
    Ok(reader)
}

/// The bytes of the entries that hold data, and the number of entries that are not folders.
fn sevenz_totals(files: &[ArchiveEntry]) -> (u64, u64) {
    files
        .iter()
        .filter(|e| !e.is_directory)
        .fold((0, 0), |(bytes, files), entry| {
            (bytes.saturating_add(entry.size), files + 1)
        })
}

/// The Unix mode that a 7z entry carries, if it does.
fn sevenz_unix_mode(entry: &ArchiveEntry) -> Option<u32> {
    (entry.has_windows_attributes && entry.windows_attributes & SEVENZ_UNIX_EXTENSION != 0)
        .then_some(entry.windows_attributes >> 16)
}

/// The time of a 7z entry. Those out of the range of the system's time are left out.
fn sevenz_modified(entry: &ArchiveEntry) -> Option<SystemTime> {
    // 100 ns steps since 1601, against seconds since 1970
    const STEPS: u64 = 10_000_000;
    const EPOCH_GAP: u64 = 11_644_473_600;
    if !entry.has_last_modified_date {
        return None;
    }
    let steps = u64::from(entry.last_modified_date);
    let since_unix = Duration::new(steps / STEPS, (steps % STEPS) as u32 * 100);
    if since_unix.as_secs() >= EPOCH_GAP {
        SystemTime::UNIX_EPOCH.checked_add(since_unix - Duration::from_secs(EPOCH_GAP))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(EPOCH_GAP) - since_unix)
    }
}

/// The path of a 7z entry below the destination, or `None` if it is empty, absolute or leads out.
fn sevenz_enclosed_name(name: &str) -> Option<PathBuf> {
    if name.contains('\0') {
        return None;
    }
    enclosed_name(Path::new(name))
}

/// The path of an entry below the destination, or `None` if it is empty, absolute or leads out.
fn enclosed_name(name: &Path) -> Option<PathBuf> {
    use std::path::Component;

    let mut path = PathBuf::new();
    for component in name.components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

/// An error for what an archive holds that cannot be what a sound archive holds.
fn sevenz_invalid(reason: impl ToString) -> SevenZError {
    SevenZError::Other(reason.to_string().into())
}

/// Unpacks the 7z archive in `source` into the empty folder `directory`. Entries that would
/// reach outside of it are refused, as are links that point out of it.
fn sevenz_extract<R: Read + io::Seek>(
    source: R,
    password: Option<&str>,
    encrypted: &Cell<bool>,
    directory: &Path,
    controller: &Controller,
) -> Result<(), SevenZError> {
    let mut archive = open_7z(source, password, encrypted)?;
    let (total_bytes, total_files) = sevenz_totals(&archive.archive().files);
    let check = || checkpoint(controller).map_err(io::Error::other);
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let mut bytes_before = 0u64;
    let mut files_done = 0u64;
    let mut dirty_fds = Vec::with_capacity(SYNC_BATCH);
    let mut target_dirs = HashSet::new();
    // What is set once everything is in place, as it would change or hinder the unpacking
    let mut modes: Vec<(PathBuf, u32)> = Vec::new();
    let mut times: Vec<(PathBuf, SystemTime, bool)> = Vec::new();

    archive.for_each_entries(|entry, data| {
        check()?;
        // Not an entry to unpack, but one that tells another to be removed
        if entry.is_anti_item {
            return Ok(true);
        }
        let relative = sevenz_enclosed_name(entry.name())
            .ok_or_else(|| sevenz_invalid("Invalid file path"))?;
        let outpath = directory.join(&relative);
        // Never write through a symlink, whether it came from this archive or already existed
        ensure_no_symlink_components(directory, &relative).map_err(sevenz_invalid)?;
        let modified = sevenz_modified(entry);
        let mode = sevenz_unix_mode(entry);

        if entry.is_directory {
            make_writable_dir_all(&outpath, &mut target_dirs)?;
            if let Some(modified) = modified {
                times.push((outpath.clone(), modified, false));
            }
            if let Some(mode) = mode {
                modes.push((outpath, mode));
            }
            return Ok(true);
        }

        let report = |bytes_done: u64| {
            controller.set_snapshot(ProgressSnapshot {
                bytes_done,
                total_bytes: Some(total_bytes),
                files_done,
                total_files: Some(total_files),
                current_path: Some(outpath.clone()),
            });
            controller.set_progress(bytes_done as f32 / total_bytes.max(1) as f32);
        };
        report(bytes_before);
        if let Some(parent) = outpath.parent() {
            make_writable_dir_all(parent, &mut target_dirs)?;
        }

        if mode.is_some_and(|mode| mode & 0o170000 == 0o120000) {
            // The declared size is untrusted: bound what is read before allocating anything
            let mut target = Vec::new();
            data.take(MAX_SYMLINK_TARGET_LEN + 1)
                .read_to_end(&mut target)?;
            if target.len() as u64 > MAX_SYMLINK_TARGET_LEN {
                return Err(sevenz_invalid("Symlink target too long"));
            }
            ensure_symlink_target_inside(&relative, &target).map_err(sevenz_invalid)?;
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                std::os::unix::fs::symlink(std::ffi::OsString::from_vec(target), &outpath)?;
            }
            #[cfg(not(unix))]
            return Err(SevenZError::Unsupported("Symbolic links".into()));
            if let Some(modified) = modified {
                times.push((outpath, modified, true));
            }
            bytes_before = bytes_before.saturating_add(entry.size);
            files_done += 1;
            return Ok(true);
        }

        let mut outfile = fs::File::create(&outpath)?;
        let mut current = 0u64;
        loop {
            check()?;
            let count = data.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            destination::reach(Stage::Write, &outpath)?;
            outfile.write_all(&buffer[..count])?;
            current += count as u64;
            report(bytes_before.saturating_add(current.min(entry.size)));
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            // The bits that grant more than the owner's own access to others are not carried over
            outfile.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        }
        if let Some(modified) = modified {
            outfile.set_modified(modified)?;
        }
        dirty_fds.push(outfile);
        if dirty_fds.len() >= SYNC_BATCH {
            for fd in dirty_fds.drain(..) {
                save(&fd, directory)?;
            }
        }
        bytes_before = bytes_before.saturating_add(entry.size);
        files_done += 1;
        Ok(true)
    })?;

    report_all_done(controller);
    finish_unpacking(modes, times, dirty_fds, target_dirs, directory, controller)?;
    Ok(())
}

/// Sets the `modes` and `times` of what was unpacked into `directory` and saves it, once
/// everything is in place. `times` tells which paths are symlinks, whose own time is set.
fn finish_unpacking(
    mut modes: Vec<(PathBuf, u32)>,
    times: Vec<(PathBuf, SystemTime, bool)>,
    dirty_fds: Vec<fs::File>,
    target_dirs: HashSet<PathBuf>,
    directory: &Path,
    controller: &Controller,
) -> io::Result<()> {
    let check = || checkpoint(controller).map_err(io::Error::other);
    #[cfg(unix)]
    {
        use std::cmp::Reverse;
        use std::os::unix::fs::PermissionsExt;

        // Children come before the parent that may stop being writable
        modes.sort_by_key(|(path, _)| Reverse(path.components().count()));
        for (path, mode) in modes {
            check()?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    #[cfg(not(unix))]
    modes.clear();
    for (path, modified, is_symlink) in times {
        check()?;
        let time = filetime::FileTime::from_system_time(modified);
        if is_symlink {
            // Do not follow the link when setting its time
            filetime::set_symlink_file_times(&path, time, time)?;
        } else {
            filetime::set_file_mtime(&path, time)?;
        }
    }
    for fd in dirty_fds {
        check()?;
        save(&fd, directory)?;
    }
    for dir in target_dirs {
        check()?;
        save(&fs::File::open(dir)?, directory)?;
    }
    Ok(())
}

/// Reads the 7z archive at `path` to its end, checking the checksum of every entry and of the
/// headers. Nothing is written anywhere.
fn verify_7z(
    path: &Path,
    password: Option<&str>,
    invalid: impl FnOnce() -> String,
    controller: &Controller,
) -> Result<(), OperationError> {
    let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
    let file = io::BufReader::new(Controlled::new(file, controller.clone()));
    let encrypted = Cell::new(false);
    check_7z(file, password, &encrypted, controller).map_err(|e| {
        let ambiguous = password.is_some() && encrypted.get();
        sevenz_error(e, invalid, &display_name(path), ambiguous, controller)
    })
}

fn check_7z<R: Read + io::Seek>(
    source: R,
    password: Option<&str>,
    encrypted: &Cell<bool>,
    controller: &Controller,
) -> Result<(), SevenZError> {
    let mut archive = open_7z(source, password, encrypted)?;
    let (total_bytes, total_files) = sevenz_totals(&archive.archive().files);
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let mut bytes_before = 0u64;
    let mut files_done = 0u64;
    archive.for_each_entries(|entry, mut data| {
        checkpoint(controller).map_err(io::Error::other)?;
        if entry.is_directory || entry.is_anti_item {
            return Ok(true);
        }
        // The entry fails at its end if its checksum does not match
        let read = consume(&mut data, &mut buffer, controller, |read| {
            let bytes_done = bytes_before.saturating_add(read.min(entry.size));
            controller.set_progress(bytes_done as f32 / total_bytes.max(1) as f32);
            controller.update_snapshot(|snapshot| {
                snapshot.bytes_done = bytes_done;
                snapshot.total_bytes = Some(total_bytes);
                snapshot.files_done = files_done;
                snapshot.total_files = Some(total_files);
            });
        })?;
        if read != entry.size {
            return Err(sevenz_invalid("Entry is shorter than listed"));
        }
        bytes_before = bytes_before.saturating_add(entry.size);
        files_done += 1;
        Ok(true)
    })
}

/// Explains an error met while reading a 7z archive. `ambiguous` is whether a password was given
/// for encrypted data, which makes a wrong password look like damage.
fn sevenz_error(
    error: SevenZError,
    invalid: impl FnOnce() -> String,
    name: &str,
    ambiguous: bool,
    controller: &Controller,
) -> OperationError {
    let explain = |message: String| OperationError::from_err(message, controller);
    match error {
        SevenZError::PasswordRequired | SevenZError::MaybeBadPassword(_) => {
            OperationError::from_kind(OperationErrorType::PasswordRequired, controller)
        }
        SevenZError::UnsupportedCompressionMethod(method) => {
            log::warn!("unsupported 7z method {method}");
            explain(fl!(
                "extract-unsupported-7z-method",
                name = name,
                method = method
            ))
        }
        SevenZError::MaxMemLimited { .. } => {
            log::warn!("7z archive needs too much memory: {error:?}");
            explain(fl!("extract-7z-too-large", name = name))
        }
        SevenZError::UnsupportedVersion { .. }
        | SevenZError::ExternalUnsupported
        | SevenZError::Unsupported(_)
        | SevenZError::EntryLimitExceeded { .. }
        | SevenZError::TotalSizeLimitExceeded { .. } => {
            log::warn!("unsupported 7z archive: {error:?}");
            explain(fl!("extract-unsupported-7z", name = name))
        }
        // The system's own errors, and a stopped operation, are not the archive's fault
        SevenZError::Io(ref cause, _) | SevenZError::FileOpen(ref cause, _)
            if controller.is_cancelled()
                || controller.is_failed()
                || system_cause(cause).is_some() =>
        {
            OperationError::from_err(error, controller)
        }
        // A wrong password can also look like damage, so then neither is claimed
        _ if ambiguous && !controller.is_cancelled() => {
            log::warn!("encrypted 7z failed: {error:?}");
            explain(fl!("test-password-or-damage"))
        }
        _ if controller.is_cancelled() => OperationError::from_err(error, controller),
        _ => {
            log::warn!("invalid archive: {error:?}");
            explain(invalid())
        }
    }
}

/// Why the RAR archive at `path` cannot be read here, if it cannot: libarchive is missing, or the
/// file is one volume of several, whose entries can continue in files that are not read.
fn rar_limit(path: &Path, controller: &Controller) -> Result<Option<String>, OperationError> {
    let name = display_name(path);
    if !libarchive::available() {
        return Ok(Some(fl!("extract-rar-needs-libarchive", name = name)));
    }
    let mut head = Vec::with_capacity(64);
    fs::File::open(path)
        .and_then(|file| file.take(64).read_to_end(&mut head))
        .map_err(|e| OperationError::from_err(e, controller))?;
    Ok(rar_is_volume(&head).then(|| fl!("extract-rar-volume", name = name)))
}

/// Whether the main header, after the signature at the start of `head`, marks a volume of an
/// archive split into several. A head that cannot be parsed is left for libarchive to judge.
fn rar_is_volume(head: &[u8]) -> bool {
    match head {
        // RAR 4: the main header has type 0x73, and flag 0x0001 for a volume
        [
            b'R',
            b'a',
            b'r',
            b'!',
            0x1a,
            0x07,
            0x00,
            _,
            _,
            0x73,
            flags,
            ..,
        ] => flags & 0x01 != 0,
        // RAR5: after a CRC, the size, type 1 for the main header, its flags with the sizes they
        // announce, and then the archive flags, with 0x0001 for a volume
        [
            b'R',
            b'a',
            b'r',
            b'!',
            0x1a,
            0x07,
            0x01,
            0x00,
            _,
            _,
            _,
            _,
            rest @ ..,
        ] => {
            let mut fields = Rar5Fields(rest);
            let mut volume = || {
                fields.vint()?;
                if fields.vint()? != 1 {
                    return None;
                }
                let flags = fields.vint()?;
                for announced in [0x01, 0x02] {
                    if flags & announced != 0 {
                        fields.vint()?;
                    }
                }
                Some(fields.vint()? & 0x01 != 0)
            };
            volume().unwrap_or(false)
        }
        _ => false,
    }
}

/// The fields of a RAR5 header, read from the front.
struct Rar5Fields<'a>(&'a [u8]);

impl<'a> Rar5Fields<'a> {
    /// A number of up to ten bytes of seven bits each, the lowest first, the last without its
    /// high bit set.
    fn vint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for (i, &byte) in self.0.iter().enumerate().take(10) {
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                self.0 = &self.0[i + 1..];
                return Some(value);
            }
        }
        None
    }

    fn u32(&mut self) -> Option<u32> {
        let (bytes, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*bytes))
    }

    fn take(&mut self, len: u64) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(usize::try_from(len).ok()?)?;
        self.0 = rest;
        Some(taken)
    }
}

/// The number of files with data in the RAR archive read from `source` whose checksum libarchive
/// does not check: those stored without compression, and in RAR5 those that carry none.
///
/// libarchive has read the same headers without fault before, so an error here tells only that
/// the number is unknown.
fn rar_unchecked_files(
    mut source: impl Read + io::Seek,
    controller: &Controller,
) -> io::Result<u64> {
    let len = source.seek(io::SeekFrom::End(0))?;
    source.rewind()?;
    let mut source = io::BufReader::new(source);
    let mut signature = [0; 7];
    source.read_exact(&mut signature)?;
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed RAR header");
    if signature != *b"Rar!\x1a\x07\x00" {
        let mut last = [0];
        source.read_exact(&mut last)?;
        if signature != *b"Rar!\x1a\x07\x01" || last != [0] {
            return Err(malformed());
        }
        return rar5_unchecked_files(source, len, controller);
    }
    let mut unchecked = 0;
    loop {
        checkpoint(controller).map_err(io::Error::other)?;
        // The CRC, type, flags and size of the header, which libarchive checked. libarchive
        // accepts an archive that ends without an end header.
        if source.fill_buf()?.is_empty() {
            return Ok(unchecked);
        }
        let mut start = [0; 7];
        source.read_exact(&mut start)?;
        let kind = start[2];
        let flags = u16::from_le_bytes([start[3], start[4]]);
        let size = usize::from(u16::from_le_bytes([start[5], start[6]]));
        let mut header = vec![0; size.checked_sub(7).ok_or_else(malformed)?];
        source.read_exact(&mut header)?;
        let field = |at: usize| -> io::Result<u64> {
            let bytes = header.get(at - 7..at - 3).ok_or_else(malformed)?;
            Ok(u64::from(u32::from_le_bytes(bytes.try_into().unwrap())))
        };
        // Blocks with data after them say how much in their first field
        let mut data = if flags & 0x8000 != 0 { field(7)? } else { 0 };
        match kind {
            // A file. The high halves of its sizes are kept after its attributes if it is large.
            0x74 => {
                let large = flags & 0x0100 != 0;
                if large {
                    data |= field(32)? << 32;
                }
                let size = field(11)? | if large { field(36)? << 32 } else { 0 };
                let stored = *header.get(25 - 7).ok_or_else(malformed)? == 0x30;
                let directory = flags & 0x00e0 == 0x00e0;
                if stored && !directory && size > 0 {
                    unchecked += 1;
                }
            }
            // The end of the archive
            0x7b => return Ok(unchecked),
            _ => {}
        }
        skip_rar_data(&mut source, data, len)?;
    }
}

/// Skips `data` bytes of `source`, which fails like a read if that passes its end at `len`.
fn skip_rar_data(source: &mut (impl BufRead + io::Seek), data: u64, len: u64) -> io::Result<()> {
    let data = i64::try_from(data).map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    source.seek_relative(data)?;
    if source.stream_position()? > len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

/// [`rar_unchecked_files`] for RAR5, after the signature, in a file of `len` bytes.
fn rar5_unchecked_files(
    mut source: impl BufRead + io::Seek,
    len: u64,
    controller: &Controller,
) -> io::Result<u64> {
    // The format allows no larger header
    const MAX_HEADER: u64 = 2 * 1024 * 1024;
    let malformed = || io::Error::new(io::ErrorKind::InvalidData, "malformed RAR5 header");
    let mut unchecked = 0;
    loop {
        checkpoint(controller).map_err(io::Error::other)?;
        // The CRC of the header, which libarchive checked, and then its size. libarchive
        // accepts an archive that ends without an end header.
        if source.fill_buf()?.is_empty() {
            return Ok(unchecked);
        }
        source.read_exact(&mut [0; 4])?;
        let mut size = Vec::with_capacity(10);
        while size.last().is_none_or(|byte| byte & 0x80 != 0) && size.len() < 10 {
            let mut byte = [0];
            source.read_exact(&mut byte)?;
            size.push(byte[0]);
        }
        let size = Rar5Fields(&size).vint().ok_or_else(malformed)?;
        if size > MAX_HEADER {
            return Err(malformed());
        }
        let mut header = vec![0; size as usize];
        source.read_exact(&mut header)?;

        let mut fields = Rar5Fields(&header);
        let (kind, flags) = (fields.vint(), fields.vint());
        let (Some(kind), Some(flags)) = (kind, flags) else {
            return Err(malformed());
        };
        let extra = if flags & 0x01 != 0 {
            fields.vint()
        } else {
            Some(0)
        };
        let data = if flags & 0x02 != 0 {
            fields.vint()
        } else {
            Some(0)
        };
        let (Some(extra), Some(data)) = (extra, data) else {
            return Err(malformed());
        };
        match kind {
            // A file
            2 => {
                let extra = header
                    .len()
                    .checked_sub(usize::try_from(extra).map_err(|_| malformed())?)
                    .and_then(|start| header.get(start..))
                    .ok_or_else(malformed)?;
                if rar5_file_unchecked(fields, extra).ok_or_else(malformed)? {
                    unchecked += 1;
                }
            }
            // The end of the archive
            5 => return Ok(unchecked),
            _ => {}
        }
        skip_rar_data(&mut source, data, len)?;
    }
}

/// Whether the RAR5 file header whose own fields are in `fields`, and whose extra area is
/// `extra`, describes data that libarchive does not check.
fn rar5_file_unchecked(mut fields: Rar5Fields, extra: &[u8]) -> Option<bool> {
    let flags = fields.vint()?;
    let size = fields.vint()?;
    fields.vint()?;
    if flags & 0x02 != 0 {
        fields.u32()?;
    }
    let crc = if flags & 0x04 != 0 {
        Some(fields.u32()?)
    } else {
        None
    };
    let stored = (fields.vint()? >> 7) & 0x07 == 0;
    // A folder or an empty file has no data
    if flags & 0x01 != 0 || size == 0 {
        return Some(false);
    }
    if stored {
        return Some(true);
    }
    // libarchive passes over a stored CRC of zero
    if crc.is_some_and(|crc| crc != 0) {
        return Some(false);
    }
    let mut records = Rar5Fields(extra);
    while !records.0.is_empty() {
        let len = records.vint()?;
        let mut record = Rar5Fields(records.take(len)?);
        // A BLAKE2sp hash
        if record.vint()? == 0x02 && record.vint()? == 0 {
            return Some(false);
        }
    }
    Some(true)
}

/// The path of a RAR entry below the destination, or `None` if it is empty, absolute or leads
/// out.
fn rar_enclosed_name(name: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(name))
    };
    #[cfg(not(unix))]
    let name = Path::new(std::str::from_utf8(name).ok()?);
    enclosed_name(name)
}

/// An error for an entry that libarchive could tell is encrypted, which it cannot read.
fn rar_encrypted() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        libarchive::ArchiveError {
            message: "encrypted entry".into(),
            encrypted: true,
        },
    )
}

/// Unpacks the RAR archive read from `source` into the empty folder `directory`. Entries that
/// would reach outside of it are refused, as are links that point out of it. libarchive checks
/// the checksum of each compressed file once its end is read; see [`rar_unchecked_files`].
fn rar_extract(source: impl Read, directory: &Path, controller: &Controller) -> io::Result<()> {
    use libarchive::Kind;

    let invalid = |reason: &str| io::Error::new(io::ErrorKind::InvalidData, reason.to_owned());
    let mut archive = libarchive::Reader::new(source)?;
    let check = || checkpoint(controller).map_err(io::Error::other);
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let mut files_done = 0u64;
    let mut dirty_fds = Vec::with_capacity(SYNC_BATCH);
    let mut target_dirs = HashSet::new();
    // What is set once everything is in place, as it would change or hinder the unpacking
    let mut modes: Vec<(PathBuf, u32)> = Vec::new();
    let mut times: Vec<(PathBuf, SystemTime, bool)> = Vec::new();

    while let Some(header) = archive.next()? {
        check()?;
        if header.encrypted {
            return Err(rar_encrypted());
        }
        let relative =
            rar_enclosed_name(&header.path).ok_or_else(|| invalid("Invalid file path"))?;
        let outpath = directory.join(&relative);
        // Never write through a symlink, whether it came from this archive or already existed
        ensure_no_symlink_components(directory, &relative).map_err(io::Error::other)?;
        controller.update_snapshot(|snapshot| {
            snapshot.files_done = files_done;
            snapshot.current_path = Some(outpath.clone());
        });
        if let Some(parent) = outpath.parent() {
            make_writable_dir_all(parent, &mut target_dirs)?;
        }
        match header.kind {
            Kind::Directory => {
                make_writable_dir_all(&outpath, &mut target_dirs)?;
                if let Some(modified) = header.modified {
                    times.push((outpath.clone(), modified, false));
                }
                modes.push((outpath, header.mode));
                continue;
            }
            Kind::Symlink(target) => {
                if target.len() as u64 > MAX_SYMLINK_TARGET_LEN {
                    return Err(invalid("Symlink target too long"));
                }
                ensure_symlink_target_inside(&relative, &target).map_err(io::Error::other)?;
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStringExt;
                    std::os::unix::fs::symlink(std::ffi::OsString::from_vec(target), &outpath)?;
                }
                #[cfg(not(unix))]
                return Err(io::Error::new(io::ErrorKind::Unsupported, "Symbolic links"));
                if let Some(modified) = header.modified {
                    times.push((outpath, modified, true));
                }
            }
            Kind::Hardlink(target) => {
                // Only to a file that this archive unpacked before, without passing a symlink
                let target =
                    rar_enclosed_name(&target).ok_or_else(|| invalid("Invalid link target"))?;
                ensure_no_symlink_components(directory, &target).map_err(io::Error::other)?;
                let target = directory.join(target);
                if !target.is_file() {
                    return Err(invalid("Hard link to a file that is not unpacked"));
                }
                fs::hard_link(target, &outpath)?;
            }
            Kind::File => {
                let mut outfile = fs::File::create(&outpath)?;
                let mut current = 0u64;
                loop {
                    check()?;
                    let count = match archive.read(&mut buffer) {
                        Ok(count) => count,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };
                    if count == 0 {
                        break;
                    }
                    destination::reach(Stage::Write, &outpath)?;
                    outfile.write_all(&buffer[..count])?;
                    current += count as u64;
                }
                if header.size.is_some_and(|size| size != current) {
                    return Err(invalid("Entry is shorter than listed"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    // The bits that grant more than access are not carried over
                    outfile.set_permissions(fs::Permissions::from_mode(header.mode & 0o777))?;
                }
                if let Some(modified) = header.modified {
                    outfile.set_modified(modified)?;
                }
                dirty_fds.push(outfile);
                if dirty_fds.len() >= SYNC_BATCH {
                    for fd in dirty_fds.drain(..) {
                        save(&fd, directory)?;
                    }
                }
            }
            Kind::Other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    libarchive::ArchiveError {
                        message: "special files are not supported".into(),
                        encrypted: false,
                    },
                ));
            }
        }
        files_done += 1;
    }
    controller.update_snapshot(|snapshot| snapshot.files_done = files_done);
    report_all_done(controller);
    finish_unpacking(modes, times, dirty_fds, target_dirs, directory, controller)
}

/// Reads the RAR archive at `path` to its end, which has libarchive check the checksums of its
/// headers and of its compressed files. Files that cannot be checked, as they are encrypted or
/// their checksum is not checked by libarchive, make the test incomplete once the others are
/// read. Nothing is written anywhere.
fn verify_rar(
    path: &Path,
    invalid: impl Fn() -> String,
    controller: &Controller,
) -> Result<(), OperationError> {
    let name = display_name(path);
    let explain = |message: String| OperationError::from_err(message, controller);
    if let Some(limit) = rar_limit(path, controller)? {
        return Err(explain(limit));
    }
    let reader = OpReader::new(path, controller.clone())
        .map_err(|e| OperationError::from_err(e, controller))?;
    let encrypted =
        check_rar(reader, controller).map_err(|e| rar_error(e, &invalid, &name, controller))?;
    let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
    let unchecked = match rar_unchecked_files(Controlled::new(file, controller.clone()), controller)
    {
        Ok(unchecked) => Ok(unchecked),
        Err(e)
            if controller.is_cancelled()
                || controller.is_failed()
                || system_cause(&e).is_some() =>
        {
            return Err(OperationError::from_err(e, controller));
        }
        // libarchive does not notice when the last entries are cut off
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            log::warn!("RAR archive is cut short: {e}");
            return Err(explain(invalid()));
        }
        Err(e) => Err(e),
    };
    if encrypted > 0 {
        return Err(explain(fl!(
            "test-rar-encrypted",
            name = name.as_str(),
            count = encrypted
        )));
    }
    match unchecked {
        Ok(0) => Ok(()),
        unchecked => {
            log::warn!("RAR files that libarchive does not check: {unchecked:?}");
            Err(explain(fl!("test-rar-unchecked", name = name)))
        }
    }
}

/// Reads every entry of the RAR archive from `source`, returning how many were encrypted and so
/// could not be read.
fn check_rar(source: impl Read, controller: &Controller) -> io::Result<u64> {
    let mut archive = libarchive::Reader::new(source)?;
    let mut buffer = vec![0; ARCHIVE_CHUNK];
    let (mut files_done, mut encrypted) = (0u64, 0u64);
    while let Some(header) = archive.next()? {
        checkpoint(controller).map_err(io::Error::other)?;
        if header.encrypted {
            encrypted += 1;
            continue;
        }
        if header.kind == libarchive::Kind::Directory {
            continue;
        }
        // The file fails at its end if its checksum does not match
        let read = consume(&mut archive, &mut buffer, controller, |_| {})?;
        if header.size.is_some_and(|size| size != read) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Entry is shorter than listed",
            ));
        }
        files_done += 1;
        controller.update_snapshot(|snapshot| snapshot.files_done = files_done);
    }
    Ok(encrypted)
}

/// Explains an error met while reading a RAR archive. What libarchive cannot read is told apart
/// from damage, and so is a failure of the system or a stopped operation.
fn rar_error(
    error: io::Error,
    invalid: impl FnOnce() -> String,
    name: &str,
    controller: &Controller,
) -> OperationError {
    let explain = |message: String| OperationError::from_err(message, controller);
    let reported = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<libarchive::ArchiveError>());
    match reported {
        _ if controller.is_cancelled()
            || controller.is_failed()
            || system_cause(&error).is_some() =>
        {
            OperationError::from_err(error, controller)
        }
        Some(reported) if reported.encrypted => {
            log::warn!("encrypted RAR: {reported}");
            explain(fl!("extract-encrypted-rar", name = name))
        }
        Some(reported) if reported.is_unsupported() => {
            log::warn!("unsupported RAR: {reported}");
            explain(fl!("extract-unsupported-rar", name = name))
        }
        _ => read_error(error, invalid, controller),
    }
}

fn zip_date_time_to_system_time(date_time: zip::DateTime) -> Option<SystemTime> {
    let dt = DateTime::new(
        date_time.year() as i16,
        date_time.month() as i8,
        date_time.day() as i8,
        date_time.hour() as i8,
        date_time.minute() as i8,
        date_time.second() as i8,
        0,
    )
    .ok()?;
    TimeZone::system()
        .to_ambiguous_zoned(dt)
        .later()
        .ok()
        .map(SystemTime::from)
}

pub fn system_time_to_zip_date_time(system_time: SystemTime) -> Option<zip::DateTime> {
    let date_time = Zoned::try_from(system_time).ok()?;

    zip::DateTime::from_date_and_time(
        date_time.year() as u16,
        date_time.month() as u8,
        date_time.day() as u8,
        date_time.hour() as u8,
        date_time.minute() as u8,
        date_time.second() as u8,
    )
    .ok()
}

#[cfg(all(test, unix))]
mod tests {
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
                &include_bytes!("../samples/archive/fixture.zip")[..],
            ),
            (
                "a.tar.gz",
                &include_bytes!("../samples/archive/fixture.tar.gz")[..],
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
            include_bytes!("../samples/archive/fixture.7z"),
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
            include_bytes!("../samples/archive/fixture-deflate64.7z"),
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
            include_bytes!("../samples/archive/fixture-encrypted.7z"),
            &dest,
        )
        .unwrap_err();
        assert!(
            matches!(error.kind, OperationErrorType::PasswordRequired),
            "{error:?}"
        );
        let right = Some("password".to_owned());
        let encrypted = include_bytes!("../samples/archive/fixture-encrypted.7z");
        extract_7z_with(root.path(), encrypted, &dest, &right).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("hello.txt")).unwrap(),
            "hello\n"
        );
    }

    #[test]
    fn damaged_7z_is_reported_when_unpacking() {
        let (root, _outside, dest) = setup();
        let bytes = include_bytes!("../samples/archive/fixture.7z");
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
        fs::write(&archive, include_bytes!("../samples/archive/fixture.7z")).unwrap();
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
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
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
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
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
}

#[cfg(all(test, unix))]
mod verify_tests {
    use super::*;
    use std::collections::BTreeMap;
    use zip::write::SimpleFileOptions;
    use zip::{AesMode, CompressionMethod, unstable::write::FileOptionsExt};

    // Made by Info-ZIP, by GNU tar with gzip and by 7-Zip, not by the crates that read them. The
    // 7z files hold the same two files; one is encrypted, with the password "password", and one
    // is compressed with Deflate64, which cannot be read.
    const ZIP: &[u8] = include_bytes!("../samples/archive/fixture.zip");
    const SEVENZ: &[u8] = include_bytes!("../samples/archive/fixture.7z");
    const SEVENZ_ENCRYPTED: &[u8] = include_bytes!("../samples/archive/fixture-encrypted.7z");
    const SEVENZ_DEFLATE64: &[u8] = include_bytes!("../samples/archive/fixture-deflate64.7z");
    const TGZ: &[u8] = include_bytes!("../samples/archive/fixture.tar.gz");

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
                    matches!(error.kind, OperationErrorType::PasswordRequired)
                        || password.is_some(),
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
}

#[cfg(all(test, unix))]
mod rar_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    // Made by WinRAR, from the tests of libarchive; see samples/archive/README.md. The files in
    // RAR4 are stored without compression.
    const RAR4: &[u8] = include_bytes!("../samples/archive/fixture.rar");
    // One file of 20131111 bytes, compressed
    const RAR4_COMPRESSED: &[u8] = include_bytes!("../samples/archive/fixture-rar4-compressed.rar");
    const RAR4_ENCRYPTED: &[u8] = include_bytes!("../samples/archive/fixture-encrypted.rar");
    const RAR5: &[u8] = include_bytes!("../samples/archive/fixture-rar5.rar");
    const RAR5_BLAKE2: &[u8] = include_bytes!("../samples/archive/fixture-rar5-blake2.rar");
    // A file with a hard link and a symlink to it, all with names beyond ASCII
    const RAR5_LINKS: &[u8] = include_bytes!("../samples/archive/fixture-rar5-links.rar");
    // a.txt and c.txt are stored, b.txt and d.txt are compressed and encrypted
    const RAR5_ENCRYPTED: &[u8] = include_bytes!("../samples/archive/fixture-rar5-encrypted.rar");

    // As unpacked by The Unarchiver, which does not use libarchive
    const RAR4_COMPRESSED_SHA256: &str =
        "49a84a381599f749f93beaf486f3d661883d45659d9f46bfde9d34f72644f208";
    const RAR5_SHA256: &str = "588870a2dade35c2650fbb7898c9a9c7f21fce7c281198604e8d0c9737f2c375";
    const RAR5_BLAKE2_SHA256: &str =
        "1e98540238b2b13d1a22f4f4fa8e2eb6c66e24d46115ffdfafd3f3f981b212e7";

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
        (tmp, result)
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
        let hard =
            dest.join("\u{24bd}\u{24d0}\u{24e1}\u{24d3} \u{24c1}\u{24d8}\u{24dd}\u{24da}.txt");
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
            let (dest, root, controller) =
                (dest.clone(), tmp.path().to_owned(), controller.clone());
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
}
