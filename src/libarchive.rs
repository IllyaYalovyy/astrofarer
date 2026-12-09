//! Reads RAR archives with the system's libarchive, which is loaded when first needed. Astrofarer
//! builds and runs without it; RAR files are then not offered for extraction.
//!
//! libarchive is BSD-licensed. The UnRAR library is not used, as its licence does not allow it in
//! a GPL program.

use libloading::Library;
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::io::{self, Read};
use std::ptr::NonNull;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

const ARCHIVE_EOF: c_int = 1;
const ARCHIVE_WARN: c_int = -20;

const AE_IFMT: u32 = 0o170000;
const AE_IFREG: u32 = 0o100000;
const AE_IFLNK: u32 = 0o120000;
const AE_IFDIR: u32 = 0o040000;

/// The oldest libarchive that reads RAR5, as `archive_version_number` tells it.
const MIN_VERSION: c_int = 3_004_000;

type Archive = c_void;
type Entry = c_void;
type ReadCallback = unsafe extern "C" fn(*mut Archive, *mut c_void, *mut *const c_void) -> isize;

/// The functions of libarchive that are used, with the library that holds them.
struct Api {
    version_number: unsafe extern "C" fn() -> c_int,
    read_new: unsafe extern "C" fn() -> *mut Archive,
    support_rar: unsafe extern "C" fn(*mut Archive) -> c_int,
    support_rar5: unsafe extern "C" fn(*mut Archive) -> c_int,
    read_open: unsafe extern "C" fn(
        *mut Archive,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut Archive, *mut c_void) -> c_int>,
        Option<ReadCallback>,
        Option<unsafe extern "C" fn(*mut Archive, *mut c_void) -> c_int>,
    ) -> c_int,
    next_header: unsafe extern "C" fn(*mut Archive, *mut *mut Entry) -> c_int,
    read_data: unsafe extern "C" fn(*mut Archive, *mut c_void, usize) -> isize,
    read_free: unsafe extern "C" fn(*mut Archive) -> c_int,
    error_string: unsafe extern "C" fn(*mut Archive) -> *const c_char,
    errno: unsafe extern "C" fn(*mut Archive) -> c_int,
    pathname: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    pathname_utf8: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    symlink: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    symlink_utf8: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    hardlink: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    hardlink_utf8: unsafe extern "C" fn(*mut Entry) -> *const c_char,
    filetype: unsafe extern "C" fn(*mut Entry) -> u32,
    perm: unsafe extern "C" fn(*mut Entry) -> u32,
    size: unsafe extern "C" fn(*mut Entry) -> i64,
    size_is_set: unsafe extern "C" fn(*mut Entry) -> c_int,
    mtime: unsafe extern "C" fn(*mut Entry) -> i64,
    mtime_nsec: unsafe extern "C" fn(*mut Entry) -> c_long,
    mtime_is_set: unsafe extern "C" fn(*mut Entry) -> c_int,
    is_data_encrypted: unsafe extern "C" fn(*mut Entry) -> c_int,
    // Kept last, so that it is dropped after nothing can call into it
    _library: Library,
}

impl Api {
    fn load() -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        const NAMES: &[&str] = &["libarchive.13.dylib"];
        #[cfg(not(target_os = "macos"))]
        const NAMES: &[&str] = &["libarchive.so.13"];

        let mut failures = Vec::new();
        for name in NAMES {
            // SAFETY: libarchive runs no code of its own when loaded
            match unsafe { Library::new(name) } {
                Ok(library) => return Self::bind(library),
                Err(error) => failures.push(error.to_string()),
            }
        }
        Err(failures.join("; "))
    }

    fn bind(library: Library) -> Result<Self, String> {
        macro_rules! bind {
            ($name:literal) => {
                // SAFETY: the type each field is given is that of the C declaration in
                // archive.h and archive_entry.h, for the platforms where time_t is 64 bits
                *unsafe { library.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| e.to_string())?
            };
        }
        if size_of::<libc::time_t>() != size_of::<i64>() {
            return Err("time_t is not 64 bits".into());
        }
        let api = Self {
            version_number: bind!("archive_version_number"),
            read_new: bind!("archive_read_new"),
            support_rar: bind!("archive_read_support_format_rar"),
            support_rar5: bind!("archive_read_support_format_rar5"),
            read_open: bind!("archive_read_open"),
            next_header: bind!("archive_read_next_header"),
            read_data: bind!("archive_read_data"),
            read_free: bind!("archive_read_free"),
            error_string: bind!("archive_error_string"),
            errno: bind!("archive_errno"),
            pathname: bind!("archive_entry_pathname"),
            pathname_utf8: bind!("archive_entry_pathname_utf8"),
            symlink: bind!("archive_entry_symlink"),
            symlink_utf8: bind!("archive_entry_symlink_utf8"),
            hardlink: bind!("archive_entry_hardlink"),
            hardlink_utf8: bind!("archive_entry_hardlink_utf8"),
            filetype: bind!("archive_entry_filetype"),
            perm: bind!("archive_entry_perm"),
            size: bind!("archive_entry_size"),
            size_is_set: bind!("archive_entry_size_is_set"),
            mtime: bind!("archive_entry_mtime"),
            mtime_nsec: bind!("archive_entry_mtime_nsec"),
            mtime_is_set: bind!("archive_entry_mtime_is_set"),
            is_data_encrypted: bind!("archive_entry_is_data_encrypted"),
            _library: library,
        };
        // SAFETY: takes nothing and returns a number
        let version = unsafe { (api.version_number)() };
        if version < MIN_VERSION {
            return Err(format!("version {version} cannot read RAR5"));
        }
        Ok(api)
    }
}

static API: LazyLock<Option<Api>> = LazyLock::new(|| {
    Api::load()
        .inspect_err(|error| log::info!("RAR archives cannot be read without libarchive: {error}"))
        .ok()
});

/// Whether RAR archives can be read here.
pub fn available() -> bool {
    API.is_some()
}

/// What libarchive reported about an archive it could not read.
#[derive(Debug)]
pub struct ArchiveError {
    pub message: String,
    /// Whether the failure was to read encrypted headers or data, which libarchive cannot do.
    pub encrypted: bool,
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ArchiveError {}

impl ArchiveError {
    /// Whether the message names a feature that this libarchive cannot read, rather than damage.
    /// libarchive tells the two apart only in its words.
    pub fn is_unsupported(&self) -> bool {
        let message = self.message.to_ascii_lowercase();
        self.encrypted
            || [
                "unsupported",
                "not supported",
                "support unavailable",
                "no support",
            ]
            .iter()
            .any(|words| message.contains(words))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Kind {
    File,
    Directory,
    /// A symbolic link, with its target.
    Symlink(Vec<u8>),
    /// A hard link to an earlier entry, by its path.
    Hardlink(Vec<u8>),
    /// A device, FIFO or socket.
    Other,
}

/// An entry of the archive, as its header describes it.
#[derive(Clone, Debug)]
pub struct Header {
    pub path: Vec<u8>,
    pub kind: Kind,
    pub mode: u32,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    /// Whether the data of the entry is encrypted, which libarchive cannot read.
    pub encrypted: bool,
}

struct Source<'r> {
    reader: Box<dyn Read + 'r>,
    buffer: Vec<u8>,
    /// The error of the last read, which libarchive only learns failed.
    error: Option<io::Error>,
}

unsafe extern "C" fn read_source(
    _archive: *mut Archive,
    data: *mut c_void,
    out: *mut *const c_void,
) -> isize {
    // SAFETY: `data` is the `Source` given to `archive_read_open`, which outlives the archive
    let source = unsafe { &mut *data.cast::<Source>() };
    loop {
        match source.reader.read(&mut source.buffer) {
            Ok(count) => {
                // SAFETY: libarchive passes a place for the pointer
                unsafe { *out = source.buffer.as_ptr().cast() };
                return count as isize;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                source.error = Some(error);
                return -1;
            }
        }
    }
}

/// An archive read with libarchive, one entry after another. The data of the entry last returned
/// by [`Reader::next`] is read with [`Read`].
pub struct Reader<'r> {
    api: &'static Api,
    archive: NonNull<Archive>,
    // Boxed, so that the pointer given to libarchive stays valid
    source: Box<Source<'r>>,
}

impl<'r> Reader<'r> {
    /// Starts to read a RAR or RAR5 archive from `reader`. The errors of `reader` are returned as
    /// they were met.
    pub fn new(reader: impl Read + 'r) -> io::Result<Self> {
        let api = API
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "libarchive is missing"))?;
        // SAFETY: takes nothing and returns a new handle, or null when out of memory
        let archive = NonNull::new(unsafe { (api.read_new)() })
            .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))?;
        let mut reader = Self {
            api,
            archive,
            source: Box::new(Source {
                reader: Box::new(reader),
                buffer: vec![0; 64 * 1024],
                error: None,
            }),
        };
        let data: *mut Source = &mut *reader.source;
        // SAFETY: the handle is valid, and `data` lives as long as it does
        let status = unsafe {
            (api.support_rar)(reader.archive.as_ptr());
            (api.support_rar5)(reader.archive.as_ptr());
            (api.read_open)(
                reader.archive.as_ptr(),
                data.cast(),
                None,
                Some(read_source),
                None,
            )
        };
        reader.check(status)?;
        Ok(reader)
    }

    /// The error that the last call returning `status` failed with, if it did.
    fn check(&mut self, status: c_int) -> io::Result<()> {
        if status >= ARCHIVE_WARN {
            return Ok(());
        }
        if let Some(error) = self.source.error.take() {
            return Err(error);
        }
        let archive = self.archive.as_ptr();
        // SAFETY: the handle is valid, and the message is copied before it can change
        let (message, errno) = unsafe {
            let message = (self.api.error_string)(archive);
            let message = if message.is_null() {
                "unknown error".to_owned()
            } else {
                CStr::from_ptr(message).to_string_lossy().into_owned()
            };
            (message, (self.api.errno)(archive))
        };
        if errno == libc::ENOMEM {
            return Err(io::Error::from_raw_os_error(errno));
        }
        // libarchive tells encryption apart only in its words, as in "RAR encryption support
        // unavailable", "Encryption is not supported" or "Reading encrypted data ..."
        let encrypted = message.to_ascii_lowercase().contains("encrypt");
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            ArchiveError { message, encrypted },
        ))
    }

    /// The next entry, or `None` after the last.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> io::Result<Option<Header>> {
        let mut entry = std::ptr::null_mut();
        // SAFETY: the handle is valid, and libarchive sets `entry` when it returns success
        let status = unsafe { (self.api.next_header)(self.archive.as_ptr(), &mut entry) };
        if status == ARCHIVE_EOF {
            return Ok(None);
        }
        self.check(status)?;
        if entry.is_null() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no entry"));
        }
        // SAFETY: `entry` stays valid until the next call on the handle
        Ok(Some(unsafe { self.header(entry) }))
    }

    /// # Safety
    /// `entry` must be the entry that libarchive returned last.
    unsafe fn header(&self, entry: *mut Entry) -> Header {
        let api = self.api;
        let text = |utf8: unsafe extern "C" fn(*mut Entry) -> *const c_char,
                    local: unsafe extern "C" fn(*mut Entry) -> *const c_char| {
            // SAFETY: both return null or a string owned by the entry, which is copied before
            // the next call
            unsafe {
                [utf8, local].into_iter().find_map(|get| {
                    let text = get(entry);
                    (!text.is_null()).then(|| CStr::from_ptr(text).to_bytes().to_vec())
                })
            }
        };
        // SAFETY: the entry is valid, as the caller ensures
        unsafe {
            let hardlink = text(api.hardlink_utf8, api.hardlink);
            let kind = match (api.filetype)(entry) & AE_IFMT {
                _ if let Some(target) = hardlink => Kind::Hardlink(target),
                AE_IFREG => Kind::File,
                AE_IFDIR => Kind::Directory,
                AE_IFLNK => Kind::Symlink(text(api.symlink_utf8, api.symlink).unwrap_or_default()),
                _ => Kind::Other,
            };
            let modified = ((api.mtime_is_set)(entry) != 0)
                .then(|| {
                    let seconds = (api.mtime)(entry);
                    let nanos =
                        Duration::from_nanos((api.mtime_nsec)(entry).clamp(0, 999_999_999) as u64);
                    if seconds >= 0 {
                        SystemTime::UNIX_EPOCH
                            .checked_add(Duration::from_secs(seconds as u64) + nanos)
                    } else {
                        SystemTime::UNIX_EPOCH
                            .checked_sub(Duration::from_secs(seconds.unsigned_abs()))
                            .and_then(|time| time.checked_add(nanos))
                    }
                })
                .flatten();
            Header {
                path: text(api.pathname_utf8, api.pathname).unwrap_or_default(),
                kind,
                mode: (api.perm)(entry) & 0o7777,
                size: ((api.size_is_set)(entry) != 0)
                    .then(|| u64::try_from((api.size)(entry)).ok())
                    .flatten(),
                modified,
                encrypted: (api.is_data_encrypted)(entry) != 0,
            }
        }
    }
}

impl Read for Reader<'_> {
    /// Reads the data of the current entry. Its checksum is checked when its end is reached.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the handle is valid and `buf` is writable for its length
        let count = unsafe {
            (self.api.read_data)(self.archive.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
        };
        if count >= 0 {
            return Ok(count as usize);
        }
        let status = c_int::try_from(count).unwrap_or(c_int::MIN);
        // Any failure counts, even a warning
        self.check(status.min(ARCHIVE_WARN - 1))?;
        Err(io::Error::other("read failed"))
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and not used after this
        unsafe { (self.api.read_free)(self.archive.as_ptr()) };
    }
}
