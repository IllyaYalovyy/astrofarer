use crate::fl;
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
use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;
use zip::result::ZipError;

pub const SUPPORTED_ARCHIVE_TYPES: &[&str] = &[
    "application/gzip",
    "application/x-compressed-tar",
    "application/x-tar",
    "application/x-zstd-compressed-tar",
    "application/zip",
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

/// Archive format told by the first bytes of a file, whatever its name claims.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Content {
    Zip,
    Gzip,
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
            _ => None,
        }
    }

    const fn mime_type(self) -> &'static str {
        match self {
            Self::Zip => "application/zip",
            Self::Gzip => "application/gzip",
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
            let archive = head(path).is_some_and(|head| {
                Content::from_head(&head).is_some() && head.get(30..38) != Some(b"mimetype")
            });
            cache.insert(path.to_path_buf(), (modified, len, archive));
            archive
        }
    }
}

/// Whether to offer extraction of a file reported as `mime`. `file` is read if the type alone
/// does not tell; pass `None` when reading it could be slow.
pub fn can_extract(mime: &Mime, file: Option<(&Path, &fs::Metadata)>) -> bool {
    if SUPPORTED_ARCHIVE_TYPES.iter().any(|t| *mime == *t) {
        return true;
    }
    // Documents and packages built on ZIP or gzip are reported correctly and are not archives
    // to the user.
    let container = [Content::Zip, Content::Gzip].iter().any(|content| {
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
        | "application/x-zstd-compressed-tar" => true,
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
            let mut reader = flate2::read::GzDecoder::new(open()?);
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
        #[cfg(feature = "bzip2")]
        "application/x-bzip"
        | "application/x-bzip-compressed-tar"
        | "application/x-bzip2"
        | "application/x-bzip2-compressed-tar" => {
            unpack(&mut bzip2::read::BzDecoder::new(open()?), &plain)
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

/// Reads the ZIP or gzip-compressed TAR at `path` to its end, checking every entry and the
/// checksums the format carries. Nothing is written anywhere, so it can simply be run again after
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

/// Decompresses every member of a gzip file, which checks the checksum and length of each. Zeros
/// after the last member are padding; anything else there is damage.
struct GzipMembers<R>(Option<flate2::bufread::GzDecoder<R>>);

impl<R: BufRead> GzipMembers<R> {
    fn new(reader: R) -> Self {
        Self(Some(flate2::bufread::GzDecoder::new(reader)))
    }
}

impl<R: BufRead> Read for GzipMembers<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(member) = &mut self.0 {
            let count = member.read(buf)?;
            if count > 0 || buf.is_empty() {
                return Ok(count);
            }
            let Some(mut rest) = self.0.take().map(flate2::bufread::GzDecoder::into_inner) else {
                break;
            };
            if rest.fill_buf()?.first() == Some(&0x1f) {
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
                        "data after the end of the gzip stream",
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
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(io::BufReader::new(file)));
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

    fn make_writable_dir_all<T: AsRef<Path>>(
        outpath: T,
        target_dirs: &mut HashSet<PathBuf>,
    ) -> Result<(), ZipError> {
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

    // Made by Info-ZIP and by GNU tar with gzip, not by the crates that read them
    const ZIP: &[u8] = include_bytes!("../samples/archive/fixture.zip");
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
            ("a.7z", b"7z\xbc\xaf\x27\x1c"),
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
