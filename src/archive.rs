use crate::mime_icon::mime_for_path;
use crate::operation::{Controller, OpReader, OperationError, OperationErrorType, SYNC_BATCH};
use astrofarer_core::progress::ProgressSnapshot;
use cosmic::iced::futures;
use jiff::Zoned;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use zip::result::ZipError;

pub const SUPPORTED_ARCHIVE_TYPES: &[&str] = &[
    "application/gzip",
    "application/x-compressed-tar",
    "application/x-tar",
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
    ".tgz",
    ".tar",
    ".zip",
];

pub fn extract(
    path: &Path,
    new_dir: &Path,
    password: &Option<String>,
    controller: &Controller,
) -> Result<(), OperationError> {
    let mime = mime_for_path(path, None, false);
    let password = password.as_deref();
    match mime.essence_str() {
        "application/gzip" | "application/x-compressed-tar" => {
            OpReader::new(path, controller.clone())
                .map(io::BufReader::new)
                .map(flate2::read::GzDecoder::new)
                .map(tar::Archive::new)
                .and_then(|mut archive| archive.unpack(new_dir))
                .map_err(|e| OperationError::from_err(e, controller))
                .map(|_| Default::default())
        }
        "application/x-tar" => OpReader::new(path, controller.clone())
            .map(io::BufReader::new)
            .map(tar::Archive::new)
            .and_then(|mut archive| archive.unpack(new_dir))
            .map_err(|e| OperationError::from_err(e, controller))
            .map(|_| Default::default()),
        "application/zip" => fs::File::open(path)
            .map(io::BufReader::new)
            .map(zip::ZipArchive::new)
            .map_err(|e| OperationError::from_err(e, controller))?
            .and_then(move |mut archive| {
                zip_extract(&mut archive, new_dir, password, controller.clone())
            })
            .map_err(|e| match e {
                ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED)
                | ZipError::InvalidPassword => {
                    OperationError::from_kind(OperationErrorType::PasswordRequired, controller)
                }
                _ => OperationError::from_err(e, controller),
            }),
        #[cfg(feature = "bzip2")]
        "application/x-bzip"
        | "application/x-bzip-compressed-tar"
        | "application/x-bzip2"
        | "application/x-bzip2-compressed-tar" => OpReader::new(path, controller.clone())
            .map(io::BufReader::new)
            .map(bzip2::read::BzDecoder::new)
            .map(tar::Archive::new)
            .and_then(|mut archive| archive.unpack(new_dir))
            .map_err(|e| OperationError::from_err(e, controller))
            .map(|_| Default::default()),
        #[cfg(feature = "lzma-rust2")]
        "application/x-xz" | "application/x-xz-compressed-tar" => {
            OpReader::new(path, controller.clone())
                .map(io::BufReader::new)
                .map(|reader| lzma_rust2::XzReader::new(reader, true))
                .map(tar::Archive::new)
                .and_then(|mut archive| archive.unpack(new_dir))
                .map_err(|e| OperationError::from_err(e, controller))
                .map(|_| Default::default())
        }
        _ => Err(OperationError::from_err(
            format!("unsupported mime type {mime:?}"),
            controller,
        )),
    }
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

    let mut buffer = vec![0; 4 * 1024 * 1024];
    let total_files = archive.len();
    // Declared sizes of the entries, as the archive lists them. Unknown if any cannot be read.
    let total_bytes = (0..total_files)
        .try_fold(0u64, |sum, i| {
            archive
                .by_index_raw(i)
                .map(|entry| sum.saturating_add(entry.size()))
        })
        .ok();
    // Bytes of the entries before the current one
    let mut bytes_before = 0u64;
    let mut dirty_fds = Vec::with_capacity(SYNC_BATCH);
    let mut target_dirs = HashSet::new();
    #[cfg(unix)]
    let mut files_by_unix_mode = Vec::with_capacity(total_files);
    let mut files_by_last_modified = Vec::with_capacity(total_files);

    for i in 0..total_files {
        futures::executor::block_on(async {
            controller
                .check()
                .await
                .map_err(|s| io::Error::other(OperationError::from_state(s, &controller)))
        })?;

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
            futures::executor::block_on(async {
                controller
                    .check()
                    .await
                    .map_err(|s| io::Error::other(OperationError::from_state(s, &controller)))
            })?;

            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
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
                fd.sync_all()?;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::cmp::Reverse;
        use std::os::unix::fs::PermissionsExt;

        if files_by_unix_mode.len() > 1 {
            // Ensure we update children's permissions before making a parent unwritable
            files_by_unix_mode.sort_by_key(|(path, _)| Reverse(path.components().count()));
        }
        for (path, mode) in files_by_unix_mode {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        }
    }

    for (path, last_modified, is_symlink) in files_by_last_modified {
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
        fd.sync_all()?;
    }
    for dir in target_dirs {
        fs::File::open(dir)?.sync_all()?;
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
