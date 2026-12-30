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
use sevenz_rust2::{Archive, ArchiveEntry, ArchiveReader, Error as SevenZError, Password};
use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};
use zip::result::ZipError;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ArchiveType {
    Tgz,
    TarZst,
    #[default]
    Zip,
}

impl ArchiveType {
    pub const fn all() -> &'static [Self] {
        &[Self::Tgz, Self::TarZst, Self::Zip]
    }

    pub const fn extension(&self) -> &str {
        match self {
            Self::Tgz => ".tgz",
            Self::TarZst => ".tar.zst",
            Self::Zip => ".zip",
        }
    }

    /// Whether the creation dialog offers a [`CompressionLevel`] for this type.
    pub const fn has_levels(&self) -> bool {
        matches!(self, Self::Tgz | Self::Zip)
    }

    /// Whether the creation dialog offers [`CompressionThreads`]: only the zstd writer of a
    /// tar.zst archive compresses on several threads.
    pub const fn has_threads(&self) -> bool {
        matches!(self, Self::TarZst)
    }
}

/// How many threads may compress a tar.zst archive. With one, the operation's own thread does
/// it, as without a choice; more are zstd worker threads.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CompressionThreads(u32);

impl Default for CompressionThreads {
    fn default() -> Self {
        Self(1)
    }
}

impl CompressionThreads {
    /// The most zstd takes on every platform
    pub const MAX: u32 = 64;

    /// `count` threads, kept within 1 and [`Self::MAX`].
    pub fn new(count: u32) -> Self {
        Self(count.clamp(1, Self::MAX))
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    /// The zstd `NbWorkers` parameter: none compresses in the calling thread.
    pub const fn zstd_workers(self) -> u32 {
        if self.0 > 1 { self.0 } else { 0 }
    }

    /// The choices offered: one up to the processors this process may use.
    pub(crate) fn choices() -> Vec<Self> {
        let available = std::thread::available_parallelism().map_or(1, |n| n.get());
        let most = u32::try_from(available).unwrap_or(Self::MAX);
        (1..=most.clamp(1, Self::MAX)).map(Self).collect()
    }
}

/// How hard a ZIP or tar.gz archive is compressed. Both use Deflate.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CompressionLevel {
    Fast,
    #[default]
    Normal,
    High,
}

impl CompressionLevel {
    pub const ALL: [Self; 3] = [Self::Fast, Self::Normal, Self::High];

    /// The Deflate level, from 1 (fastest) to 9 (smallest). Normal is the writers' default.
    pub const fn deflate_level(self) -> u32 {
        match self {
            Self::Fast => 1,
            Self::Normal => 6,
            Self::High => 9,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Fast => fl!("compression-fast"),
            Self::Normal => fl!("compression-normal"),
            Self::High => fl!("compression-high"),
        }
    }
}

impl AsRef<str> for ArchiveType {
    fn as_ref(&self) -> &str {
        self.extension()
    }
}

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
/// reported as one of `destination`, the folder the user chose. Returns the items that could not be
/// restored, by their paths in `new_dir`.
pub fn extract(
    path: &Path,
    new_dir: &Path,
    destination: &Path,
    password: &Option<String>,
    controller: &Controller,
) -> Result<Vec<PathBuf>, OperationError> {
    let password = password.as_deref();
    let name = || display_name(path);
    // Tells errors of reading the archive from errors of writing what it holds
    let source = FirstError::default();
    let open = || {
        OpReader::new(path, controller.clone())
            .map(|reader| io::BufReader::new(Recorded::new(reader, source.clone())))
            .map_err(|e| OperationError::from_err(e, controller))
    };
    let unpack = |reader: &mut dyn Read, invalid: &dyn Fn() -> String| {
        unpack_tar(reader, new_dir, controller).map_err(|e| {
            write_failure(&e, &source, destination, controller)
                .unwrap_or_else(|| read_error(e, invalid, controller))
        })
    };
    let plain = |e: io::Error| OperationError::from_err(e, controller);
    match archive_type(path).as_str() {
        "application/gzip" | "application/x-compressed-tar" => {
            let invalid = || fl!("extract-invalid-gzip-tar", name = name());
            // Look at the first header before anything is created in the destination
            check_gzip_tar(path).map_err(|e| read_error(e, invalid, controller))?;
            let mut reader = GzipMembers::new(open()?);
            unpack(&mut reader, &invalid)
        }
        "application/x-zstd-compressed-tar" => {
            let invalid = || fl!("extract-invalid-zstd-tar", name = name());
            // Look at the first header before anything is created in the destination
            check_zstd_tar(path).map_err(|e| read_error(e, invalid, controller))?;
            let mut reader =
                zstd_decoder(open()?).map_err(|e| read_error(e, invalid, controller))?;
            unpack(&mut reader, &invalid)
        }
        "application/x-tar" => unpack(&mut open()?, &|| fl!("extract-invalid-tar", name = name())),
        "application/zip" => {
            let invalid = || fl!("extract-invalid-zip", name = name());
            let file = fs::File::open(path).map_err(|e| OperationError::from_err(e, controller))?;
            // Listing a large archive reads a lot, so that can be cancelled too
            let file = Recorded::new(Controlled::new(file, controller.clone()), source.clone());
            let mut archive = zip::ZipArchive::new(io::BufReader::new(file))
                .map_err(|e| zip_error(e, invalid, controller))?;
            zip_extract(&mut archive, new_dir, password, controller.clone()).map_err(
                |e| match e {
                    ZipError::Io(ref cause)
                        if let Some(error) =
                            write_failure(cause, &source, destination, controller) =>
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
                },
            )?;
            Ok(Vec::new())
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
            .map_err(|e| {
                sevenz_io(&e)
                    .and_then(|cause| write_failure(cause, &source, destination, controller))
                    .unwrap_or_else(|| {
                        sevenz_error(
                            e,
                            invalid,
                            &name(),
                            password.is_some() && encrypted.get(),
                            controller,
                        )
                    })
            })?;
            Ok(Vec::new())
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
                Err(e) if rar_reports_encrypted(&e) => {
                    return Err(rar_error(e, invalid, &name(), controller));
                }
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
            })?;
            Ok(Vec::new())
        }
        #[cfg(feature = "bzip2")]
        "application/x-bzip"
        | "application/x-bzip-compressed-tar"
        | "application/x-bzip2"
        | "application/x-bzip2-compressed-tar" => {
            // Parallel compressors join several streams
            unpack(&mut BzipStreams::new(open()?), &|| {
                fl!("extract-invalid-bzip2-tar", name = name())
            })
        }
        #[cfg(feature = "lzma-rust2")]
        "application/x-xz" | "application/x-xz-compressed-tar" => {
            unpack(&mut lzma_rust2::XzReader::new(open()?, true), &|| {
                fl!("extract-invalid-xz-tar", name = name())
            })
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
                selection: error.selection,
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

/// Unpacks the TAR from `reader` into `directory`, reads to the end and saves what was unpacked to
/// storage. A compressed stream keeps its checksum after the last entry, and only that tells
/// whether the data is intact. Returns the items that could not be restored.
///
/// The checks for cancellation are on the unpacked side, as a little compressed input can hold a
/// very large file.
fn unpack_tar(
    reader: impl Read,
    directory: &Path,
    controller: &Controller,
) -> io::Result<Vec<PathBuf>> {
    // Opened before anything is unpacked, so that the flush also reports a failed write to a file
    // the library has already closed
    #[cfg(target_os = "linux")]
    let handle = staging_file(directory).map_err(|e| io::Error::other(Unsaved(e)))?;
    let mut archive = tar::Archive::new(Controlled::new(reader, controller.clone()));
    let not_restored = unpack_tar_entries(&mut archive, directory)?;
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    checkpoint(controller).map_err(io::Error::other)?;
    // The library writes and closes each file itself, so the whole filesystem is flushed. On FAT
    // and exFAT only saving a file or folder also empties the drive's write cache.
    #[cfg(target_os = "linux")]
    destination::reach(Stage::Save, directory)
        .and_then(|()| destination::sync_filesystem(&handle))
        .and_then(|()| handle.sync_all())
        .map_err(|e| io::Error::other(Unsaved(e)))?;
    checkpoint(controller).map_err(io::Error::other)?;
    Ok(not_restored)
}

/// An open file, already removed again, on the filesystem of the new folder `directory`.
fn staging_file(directory: &Path) -> io::Result<fs::File> {
    // The private staging parent is on the same filesystem as the new folder. Its own
    // permissions allow creating a file even if the new folder has restrictive defaults.
    let staging = directory.parent().unwrap_or(directory);
    tempfile::NamedTempFile::new_in(staging)
        .and_then(|file| {
            let (file, path) = file.into_parts();
            path.close().map(|()| file)
        })
        .map_err(|e| hidden_system_error(&e).unwrap_or(e))
}

/// Does what [`tar::Archive::unpack`] does, and tells which item an error is about. Pipes become
/// pipes. Returns the items left out: devices, pipes the drive cannot hold, and hard links to them.
fn unpack_tar_entries<R: Read>(
    archive: &mut tar::Archive<R>,
    directory: &Path,
) -> io::Result<Vec<PathBuf>> {
    let directory = &directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    let unpack = |entry: &mut tar::Entry<R>| {
        let item = entry.path()?.into_owned();
        entry.unpack_in(directory).map_err(|e| {
            // The library drops some errors of looking up a folder, and a lost drive then looks
            // like an item outside of the new folder. So the drive is asked before the archive
            // is blamed.
            let cause = hidden_system_error(&e).or_else(|| takes_files(directory).err());
            ItemError::wrap(item, cause.unwrap_or(e))
        })
    };
    let mut folders = Vec::new();
    // By their real paths, as a link in an archive can lead somewhere else later on
    let mut left_out = BTreeSet::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type() == tar::EntryType::Directory {
            folders.push(entry);
        } else if unpack(&mut entry)? {
            let item = entry.path()?;
            restore_special(&entry, &item, directory, &mut left_out)
                .map_err(|e| ItemError::wrap(item.into_owned(), e))?;
        }
    }
    let left_out: Vec<_> = left_out
        .iter()
        .map(|path| path.strip_prefix(directory).unwrap_or(path).to_path_buf())
        .collect();
    // Only now, as some drives refuse a link to a missing file
    for item in &left_out {
        remove_empty_file(&directory.join(item)).map_err(|e| ItemError::wrap(item.clone(), e))?;
    }
    // A folder can be read-only, so it gets its mode after everything inside it is in place
    folders.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut folder in folders {
        unpack(&mut folder)?;
    }
    Ok(left_out)
}

/// Removes what the library made for an item that is left out. On a drive that ignores case, another
/// item can have taken its place.
fn remove_empty_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(there) if there.is_file() && there.len() == 0 => fs::remove_file(path),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Puts a pipe in place of the empty file that the library made for the pipe `entry`, called
/// `item`. If that is not possible, for a device and for a hard link to such an item, the file's
/// real path is added to `left_out`.
fn restore_special<R: Read>(
    entry: &tar::Entry<R>,
    item: &Path,
    directory: &Path,
    left_out: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    use std::path::Component;

    let kind = entry.header().entry_type();
    let special = kind.is_fifo() || kind.is_character_special() || kind.is_block_special();
    if !special && left_out.is_empty() {
        return Ok(());
    }
    // Where the library puts it
    let path: PathBuf = std::iter::once(directory.as_os_str())
        .chain(item.components().filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        }))
        .collect();
    let restored = if special {
        let made = fs::symlink_metadata(&path)?;
        // The library makes a folder of some names
        !made.is_file()
            || made.len() > 0
            || (kind.is_fifo() && replace_by_pipe(&path, &made, directory)?)
    } else if kind.is_hard_link()
        && let Some(target) = entry.link_name()?
    {
        !left_out.contains(&real_path(&directory.join(target))?)
    } else {
        true
    };
    let path = real_path(&path)?;
    if restored {
        // An archive can hold a newer item of the same name
        left_out.remove(&path);
    } else {
        left_out.insert(path);
    }
    Ok(())
}

/// The path of the item at `path` itself, without links on the way to it.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().unwrap_or(path).canonicalize()?;
    Ok(parent.join(path.file_name().unwrap_or_default()))
}

/// Replaces the file at `path`, described by `file`, by a pipe with its mode and time. Returns
/// false and keeps the file if the drive gives no pipe but still takes files.
fn replace_by_pipe(path: &Path, file: &fs::Metadata, directory: &Path) -> io::Result<bool> {
    // Beside the new folder, as in `staging_file`
    let staging = directory.parent().unwrap_or(directory);
    let replaced = tempfile::Builder::new()
        .make_in(staging, destination::make_pipe)
        .and_then(|pipe| {
            let pipe = pipe.into_temp_path();
            // By its path, as opening a pipe waits for another program
            fs::set_permissions(&pipe, file.permissions())?;
            let modified = filetime::FileTime::from_last_modification_time(file);
            filetime::set_symlink_file_times(&pipe, modified, modified)?;
            Ok(pipe.persist(path)?)
        });
    match replaced {
        Ok(()) => Ok(true),
        // The error does not tell: rclone mounts answer with an input/output error, as a broken
        // drive does
        Err(e) if takes_files(directory).is_ok() => {
            log::warn!("no pipe at {}: {e}", path.display());
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Fails if the drive of the new folder `directory` no longer takes a file.
fn takes_files(directory: &Path) -> io::Result<()> {
    destination::reach(Stage::Write, directory)?;
    staging_file(directory).map(drop)
}

/// The system's error behind `error` of a library, without the library's own text, which names the
/// hidden folder. Whatever the library was doing, such an error is never damage.
fn hidden_system_error(error: &io::Error) -> Option<io::Error> {
    if let Some(code) = system_cause(error).and_then(io::Error::raw_os_error) {
        return Some(io::Error::from_raw_os_error(code));
    }
    // In some places a library keeps the system's error only as the start of a text
    let mut innermost: &dyn std::error::Error = error;
    while let Some(cause) = innermost.source() {
        innermost = cause;
    }
    let text = innermost.to_string();
    let (_, code) = text.split_once("(os error ")?;
    let system = io::Error::from_raw_os_error(code.split_once(')')?.0.parse().ok()?);
    // Names from the archive come later in the text, so they cannot pass for an error
    text.starts_with(&system.to_string()).then_some(system)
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
    let (item, error) = match error.get_ref().and_then(|e| e.downcast_ref::<ItemError>()) {
        Some(of_item) => (Some(&of_item.item), &of_item.error),
        None => (None, error),
    };
    // A known save failure belongs to the destination even when a library hides the OS error.
    let unsaved = error.get_ref().and_then(|e| e.downcast_ref::<Unsaved>());
    let (stage, cause) = match unsaved {
        Some(unsaved) => (Stage::Save, &unsaved.0),
        None => (Stage::Write, system_cause(error)?),
    };
    let Some(item) = item else {
        return Some(stage.error(destination, cause, controller));
    };
    let item = item.display().to_string();
    let path = destination.display().to_string();
    let error = cause.to_string();
    let message = if unsaved.is_some() {
        fl!(
            "extract-item-save-failed",
            item = item,
            path = path,
            error = error
        )
    } else {
        fl!(
            "extract-item-write-failed",
            item = item,
            path = path,
            error = error
        )
    };
    Some(OperationError::from_err(message, controller))
}

/// An error met while unpacking or saving one item of an archive.
#[derive(Debug)]
struct ItemError {
    /// The path inside the archive
    item: PathBuf,
    error: io::Error,
}

impl ItemError {
    fn wrap(item: PathBuf, error: io::Error) -> io::Error {
        io::Error::new(error.kind(), Self { item, error })
    }
}

impl std::fmt::Display for ItemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for ItemError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// An error preparing for or flushing unpacked files to storage.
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

    let target = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(target))
    };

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

    // Dirs must be writable until all normal files are extracted
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(0o700 | fs::metadata(path)?.permissions().mode()),
    )?;
    Ok(())
}

// Started from zip's `ZipArchive::extract`; adds passwords, cancellation, progress, symlink
// checks and fsync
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
    // Names the item unpacked to `path`. The new folder itself is not one.
    let of_item = |path: &Path, error: io::Error| match path.strip_prefix(directory.as_ref()) {
        Ok(item) if item != Path::new("") => ItemError::wrap(item.to_path_buf(), error),
        _ => error,
    };
    let save_item =
        |file: &fs::File, path: &Path| save(file, directory.as_ref()).map_err(|e| of_item(path, e));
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
    let mut bytes_before = 0u64;
    let mut dirty_fds = Vec::with_capacity(SYNC_BATCH);
    let mut target_dirs = HashSet::new();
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
                verifying: None,
            });
        };
        report(entry_start);

        let unpack = || -> zip::result::ZipResult<Option<fs::File>> {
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

                if let Some(mode) = file.unix_mode() {
                    files_by_unix_mode.push((outpath.clone(), mode));
                }
                return Ok(None);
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
                drop(file);

                use std::os::unix::ffi::OsStringExt;
                let target = OsString::from_vec(target);
                std::os::unix::fs::symlink(&target, outpath.as_path())?;

                return Ok(None);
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

            // The zip library's `unix_mode()` already leaves out setuid, setgid and sticky
            if let Some(mode) = file.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                outfile.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            if let Some(modified) = file.last_modified().and_then(zip_date_time_to_system_time) {
                outfile.set_modified(modified)?;
            }
            Ok(Some(outfile))
        };
        let outfile = unpack().map_err(|e| match e {
            ZipError::Io(e) => ZipError::Io(of_item(&outpath, e)),
            e => e,
        })?;

        dirty_fds.extend(outfile.map(|file| (file, outpath)));
        if dirty_fds.len() >= SYNC_BATCH {
            for (fd, path) in dirty_fds.drain(..) {
                save_item(&fd, &path)?;
            }
        }
    }
    report_all_done(&controller);
    use std::cmp::Reverse;
    use std::os::unix::fs::PermissionsExt;

    if files_by_unix_mode.len() > 1 {
        // Ensure we update children's permissions before making a parent unwritable
        files_by_unix_mode.sort_by_key(|(path, _)| Reverse(path.components().count()));
    }
    for (path, mode) in files_by_unix_mode {
        check()?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))
            .map_err(|e| of_item(&path, e))?;
    }

    for (path, last_modified, is_symlink) in files_by_last_modified {
        check()?;
        if let Some(modified) = zip_date_time_to_system_time(last_modified) {
            let file_time = filetime::FileTime::from_system_time(modified);
            if is_symlink {
                filetime::set_symlink_file_times(&path, file_time, file_time)
            } else {
                filetime::set_file_mtime(&path, file_time)
            }
            .map_err(|e| of_item(&path, e))?;
        }
    }

    for (fd, path) in dirty_fds {
        check()?;
        save_item(&fd, &path)?;
    }
    for dir in target_dirs {
        check()?;
        let folder = fs::File::open(&dir).map_err(|e| of_item(&dir, e))?;
        save_item(&folder, &dir)?;
    }

    Ok(())
}

/// The most memory, in KiB, that reading a 7z archive may ask for to hold a dictionary or a
/// header. A damaged or hostile archive can name any size.
const SEVENZ_MEMORY_LIMIT_KB: usize = 1 << 20;

/// Set in the attributes of a 7z entry that carries a Unix mode in their upper half.
const SEVENZ_UNIX_EXTENSION: u32 = 0x8000;

/// Opens the 7z archive in `source`. `encrypted` is set to whether the headers or any entry is
/// encrypted.
fn open_7z<R: Read + io::Seek>(
    mut source: R,
    password: Option<&str>,
    encrypted: &Cell<bool>,
) -> Result<ArchiveReader<R>, SevenZError> {
    // Given a password, the library blames it for every failure to read the headers. Without
    // one, only encrypted headers ask for it.
    if password.is_some() {
        match Archive::read_with_memory_limit(
            &mut source,
            &Password::empty(),
            SEVENZ_MEMORY_LIMIT_KB,
        ) {
            Err(SevenZError::PasswordRequired) => encrypted.set(true),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
    }
    let password = password.map_or_else(Password::empty, Password::new);
    let reader = ArchiveReader::new_with_memory_limit(source, password, SEVENZ_MEMORY_LIMIT_KB)?;
    let archive = reader.archive();
    encrypted
        .set(encrypted.get() || (0..archive.files.len()).any(|i| archive.is_file_encrypted(i)));
    Ok(reader)
}

/// Explains a refusal to unpack an entry to its path. What the system reported stays an I/O error,
/// as it says nothing about the archive.
fn sevenz_path_error(error: ZipError) -> SevenZError {
    match error {
        ZipError::Io(cause) => cause.into(),
        other => sevenz_invalid(other),
    }
}

/// The I/O error that `error` carries, also when the library took it for a wrong password.
fn sevenz_io(error: &SevenZError) -> Option<&io::Error> {
    match error {
        SevenZError::Io(cause, _)
        | SevenZError::FileOpen(cause, _)
        | SevenZError::MaybeBadPassword(cause) => Some(cause),
        _ => None,
    }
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
        ensure_no_symlink_components(directory, &relative).map_err(sevenz_path_error)?;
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
                verifying: None,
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
            use std::os::unix::ffi::OsStringExt;
            std::os::unix::fs::symlink(std::ffi::OsString::from_vec(target), &outpath)?;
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
    use std::cmp::Reverse;
    use std::os::unix::fs::PermissionsExt;

    // Children come before the parent that may stop being writable
    modes.sort_by_key(|(path, _)| Reverse(path.components().count()));
    for (path, mode) in modes {
        check()?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o777))?;
    }
    for (path, modified, is_symlink) in times {
        check()?;
        let time = filetime::FileTime::from_system_time(modified);
        if is_symlink {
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
/// for encrypted data, which makes a wrong password look like damage. Without it the password
/// cannot be the reason, whatever the library says.
fn sevenz_error(
    error: SevenZError,
    invalid: impl FnOnce() -> String,
    name: &str,
    ambiguous: bool,
    controller: &Controller,
) -> OperationError {
    let explain = |message: String| OperationError::from_err(message, controller);
    let error = match error {
        SevenZError::MaybeBadPassword(cause) if !ambiguous => cause.into(),
        error => error,
    };
    // The library's own text for an I/O error repeats a guess about the password
    let shown = sevenz_io(&error).map_or_else(|| error.to_string(), ToString::to_string);
    match error {
        _ if controller.is_cancelled() => OperationError::from_err(shown, controller),
        // The system's own errors are not the archive's fault, nor the password's
        _ if sevenz_io(&error)
            .is_some_and(|cause| controller.is_failed() || system_cause(cause).is_some()) =>
        {
            OperationError::from_err(shown, controller)
        }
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
        // A wrong password can also look like damage, so then neither is claimed
        _ if ambiguous => {
            log::warn!("encrypted 7z failed: {error:?}");
            explain(fl!("test-password-or-damage"))
        }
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
/// An error tells only that the number is unknown, except [`rar_encrypted`], which tells that the
/// headers after the first are encrypted, so that nothing more can be read of them.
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
        // The CRC, type, flags and size of the header, which libarchive checked. A complete
        // archive from before RAR 3.0, or made with the `-en` switch, has no end header, and
        // unrar accepts it, so one that is cut between two entries cannot be told apart.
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
            // The archive header, whose password flag means that every header after it is
            // encrypted, so that what follows is not made of headers
            0x73 if flags & 0x0080 != 0 => return Err(rar_encrypted()),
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
        // The CRC of the header, which libarchive checked, and then its size. Every RAR5
        // archive ends with an end header, so input that ends before one is cut short, though
        // libarchive accepts it.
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
            // The encryption of the archive, after which every header is encrypted
            4 => return Err(rar_encrypted()),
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
    let name = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(name))
    };
    enclosed_name(name)
}

/// Whether `error` says that what was read is encrypted, which libarchive cannot read.
fn rar_reports_encrypted(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|e| e.downcast_ref::<libarchive::ArchiveError>())
        .is_some_and(|reported| reported.encrypted)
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
                use std::os::unix::ffi::OsStringExt;
                std::os::unix::fs::symlink(std::ffi::OsString::from_vec(target), &outpath)?;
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
                use std::os::unix::fs::PermissionsExt;
                // The bits that grant more than access are not carried over
                outfile.set_permissions(fs::Permissions::from_mode(header.mode & 0o777))?;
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
    let date_time = DateTime::try_from(date_time).ok()?;
    TimeZone::system()
        .to_ambiguous_zoned(date_time)
        .later()
        .ok()
        .map(SystemTime::from)
}

pub fn system_time_to_zip_date_time(system_time: SystemTime) -> Option<zip::DateTime> {
    Zoned::try_from(system_time)
        .ok()?
        .datetime()
        .try_into()
        .ok()
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(all(test, unix))]
mod verify_tests;

#[cfg(all(test, unix))]
mod rar_tests;
