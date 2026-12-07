//! Extraction into a new folder that only appears once it is complete.
//!
//! The archive is unpacked into a hidden folder, private to the user, inside the destination.
//! Being on the same file system, it is then renamed to its final name in one step. A process
//! that is killed can leave the hidden folder behind, but never a partial folder under that name.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::destination::{self, Stage};
use super::{Controller, OperationError, checkpoint, unique_path};

/// Start of the name of the hidden folder that holds an unfinished extraction.
const STAGING_PREFIX: &str = ".astrofarer-extract-";

/// Runs `fill` on an empty folder and then moves that folder to `to/name`, or to a numbered name
/// if that one is taken. Nothing that exists is replaced. If `fill` fails or the operation is
/// cancelled, everything written is removed, and what cannot be removed is named in the error.
pub fn into_new_folder(
    to: &Path,
    name: &str,
    controller: &Controller,
    fill: impl FnOnce(&Path) -> Result<(), OperationError>,
) -> Result<PathBuf, OperationError> {
    let create = |e: io::Error| Stage::Create.error(to, &e, controller);
    let mut staging = Staging::new(to).map_err(create)?;
    let staging_path = staging.path().to_path_buf();
    // The staging folder is private. The one inside gets the permissions of any new folder.
    let folder = staging_path.join("folder");
    fs::create_dir(&folder)
        .map_err(create)
        .and_then(|()| fill(&folder))
        // A cancellation that arrived after the last read still counts
        .and_then(|()| checkpoint(controller))
        .and_then(|()| {
            publish(&folder, to, name).map_err(|unpublished| {
                let error = Stage::Publish.error(to, &unpublished.error, controller);
                match unpublished.placeholder {
                    Some(path) => destination::left_behind(error, &path),
                    None => error,
                }
            })
        })
        .map_err(|error| destination::discarded(error, &staging_path, staging.remove()))
}

/// A hidden folder that is removed with its contents when dropped.
struct Staging(Option<tempfile::TempDir>);

impl Staging {
    fn new(dir: &Path) -> io::Result<Self> {
        destination::reach(Stage::Create, dir)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(STAGING_PREFIX).suffix(".part");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        builder.tempdir_in(dir).map(|dir| Self(Some(dir)))
    }

    /// The folder, until it is removed.
    fn path(&self) -> &Path {
        self.0
            .as_ref()
            .map_or(Path::new(""), tempfile::TempDir::path)
    }

    /// Removes the folder with its contents. Does nothing the second time.
    fn remove(&mut self) -> io::Result<()> {
        let Some(dir) = self.0.take() else {
            return Ok(());
        };
        let dir = dir.keep();
        destination::connected(&dir)?;
        // An archive can hold read-only folders, which would keep their contents from removal
        #[cfg(unix)]
        make_removable(&dir);
        fs::remove_dir_all(dir)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let path = self.path().to_path_buf();
        // Only after publishing, when the result is in place, or while unwinding
        if let Err(err) = self.remove() {
            log::warn!("failed to remove {}: {err}", path.display());
        }
    }
}

/// Gives the owner full access to `dir` and every folder below it, without following links.
#[cfg(unix)]
fn make_removable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Err(err) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
        log::warn!("failed to make {} removable: {err}", dir.display());
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            make_removable(&entry.path());
        }
    }
}

/// Why a folder could not be moved to its name.
#[derive(Debug)]
struct Unpublished {
    error: io::Error,
    /// The empty folder that claimed the name and could not be removed
    placeholder: Option<PathBuf>,
}

impl From<io::Error> for Unpublished {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            placeholder: None,
        }
    }
}

/// Moves `folder` to `to/name`, or to a numbered name, without replacing anything.
fn publish(folder: &Path, to: &Path, name: &str) -> Result<PathBuf, Unpublished> {
    // Moving a folder to another parent needs write access to it, which an archive can deny
    #[cfg(unix)]
    let read_only = {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::metadata(folder)?.permissions();
        let mode = permissions.mode();
        if mode & 0o200 == 0 {
            fs::set_permissions(folder, fs::Permissions::from_mode(mode | 0o200))?;
            Some(permissions)
        } else {
            None
        }
    };

    let target = loop {
        // A dangling link also holds its name
        let target = unique_path(&to.join(name), to, |path| path.symlink_metadata().is_ok());
        match rename_new(folder, &target) {
            Ok(()) => break target,
            // Taken since it was looked at
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };

    #[cfg(unix)]
    if let Some(permissions) = read_only
        && let Err(err) = fs::set_permissions(&target, permissions)
    {
        // The folder is complete and in place; only its mode differs
        log::warn!("failed to restore mode of {}: {err}", target.display());
    }
    Ok(target)
}

/// Renames the folder `from` to `to`, failing with `AlreadyExists` if anything has that name.
fn rename_new(from: &Path, to: &Path) -> Result<(), Unpublished> {
    destination::reach(Stage::Publish, to)?;
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = |path: &Path| CString::new(path.as_os_str().as_bytes());
        let (c_from, c_to) = (
            c_path(from).map_err(io::Error::from)?,
            c_path(to).map_err(io::Error::from)?,
        );
        // SAFETY: both paths are NUL-terminated strings that outlive the call
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                c_from.as_ptr(),
                libc::AT_FDCWD,
                c_to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Some file systems do not support the flag
        if !matches!(
            error.raw_os_error(),
            Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
        ) {
            return Err(error.into());
        }
    }
    rename_over_reserved(from, to)
}

/// [`rename_new`] where the system cannot rename without replacing.
fn rename_over_reserved(from: &Path, to: &Path) -> Result<(), Unpublished> {
    // Creating a folder claims the name; the rename then replaces only that empty folder
    #[cfg(unix)]
    fs::create_dir(to)?;
    destination::reach(Stage::Publish, to)
        .and_then(|()| fs::rename(from, to))
        .map_err(|error| {
            #[cfg(unix)]
            let placeholder = destination::connected(to)
                .and_then(|()| fs::remove_dir(to))
                .is_err()
                .then(|| to.to_path_buf());
            #[cfg(not(unix))]
            let placeholder = None;
            Unpublished { error, placeholder }
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::OperationErrorType;
    use super::super::destination::fault::Disconnect;
    use super::*;
    use crate::fl;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tempfile::tempdir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        path.symlink_metadata().unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn folder_appears_only_once_filled() {
        let tmp = tempdir().unwrap();
        let to = tmp.path();
        let plain = to.join("plain");
        fs::create_dir(&plain).unwrap();

        let out = into_new_folder(to, "out", &Controller::default(), |dir| {
            fs::write(dir.join("file"), "data").unwrap();
            assert!(!to.join("out").exists());
            let staging = dir.parent().unwrap();
            assert_eq!(staging.parent(), Some(to));
            let name = staging.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(STAGING_PREFIX), "{name}");
            assert_eq!(mode(staging) & 0o777, 0o700);
            Ok(())
        })
        .unwrap();

        assert_eq!(out, to.join("out"));
        assert_eq!(fs::read_to_string(out.join("file")).unwrap(), "data");
        assert_eq!(mode(&out), mode(&plain));
        assert_eq!(names(to), ["out", "plain"]);
    }

    #[test]
    fn failure_removes_read_only_folders_and_follows_no_link() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o750)).unwrap();
        let to = tmp.path().join("to");
        fs::create_dir(&to).unwrap();
        let controller = Controller::default();

        into_new_folder(&to, "out", &controller, |dir| {
            fs::create_dir_all(dir.join("locked/closed")).unwrap();
            fs::write(dir.join("locked/closed/file"), "data").unwrap();
            symlink(&outside, dir.join("locked/link")).unwrap();
            for (path, bits) in [("locked/closed", 0o000), ("locked", 0o555), ("", 0o555)] {
                fs::set_permissions(dir.join(path), fs::Permissions::from_mode(bits)).unwrap();
            }
            Err(OperationError::from_err("damaged", &controller))
        })
        .unwrap_err();

        assert!(names(&to).is_empty());
        assert_eq!(mode(&outside), 0o750);
    }

    #[test]
    fn cancellation_after_filling_publishes_nothing() {
        let tmp = tempdir().unwrap();
        let controller = Controller::default();

        into_new_folder(tmp.path(), "out", &controller, |dir| {
            fs::write(dir.join("file"), "data").unwrap();
            controller.cancel();
            Ok(())
        })
        .unwrap_err();

        assert!(controller.is_cancelled());
        assert!(names(tmp.path()).is_empty());
    }

    #[test]
    fn name_taken_while_filling_is_not_replaced() {
        let tmp = tempdir().unwrap();
        let to = tmp.path();

        let out = into_new_folder(to, "out", &Controller::default(), |dir| {
            fs::write(dir.join("file"), "new").unwrap();
            // Another program takes the name, with a folder that a plain rename would replace
            fs::create_dir(to.join("out")).unwrap();
            Ok(())
        })
        .unwrap();

        assert_ne!(out, to.join("out"));
        assert!(names(&to.join("out")).is_empty());
        assert_eq!(fs::read_to_string(out.join("file")).unwrap(), "new");
        assert_eq!(names(to).len(), 2);
    }

    #[test]
    fn dangling_link_keeps_its_name() {
        let tmp = tempdir().unwrap();
        let to = tmp.path();
        symlink("missing", to.join("out")).unwrap();

        let out = into_new_folder(to, "out", &Controller::default(), |_| Ok(())).unwrap();

        assert_ne!(out, to.join("out"));
        assert_eq!(fs::read_link(to.join("out")).unwrap(), Path::new("missing"));
        assert!(out.is_dir());
    }

    #[test]
    fn read_only_result_is_published_with_its_mode() {
        let tmp = tempdir().unwrap();

        let out = into_new_folder(tmp.path(), "out", &Controller::default(), |dir| {
            fs::write(dir.join("file"), "data").unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
            Ok(())
        })
        .unwrap();

        assert_eq!(mode(&out), 0o555);
        assert_eq!(fs::read_to_string(out.join("file")).unwrap(), "data");
        assert_eq!(names(tmp.path()), ["out"]);
        fs::set_permissions(&out, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn folder_that_cannot_be_published_or_removed_is_named() {
        let tmp = tempdir().unwrap();
        let to = tmp.path().join("to");
        fs::create_dir(&to).unwrap();
        let mut staging = PathBuf::new();
        let mut protected = false;

        let result = into_new_folder(&to, "out", &Controller::default(), |dir| {
            fs::write(dir.join("file"), "data").unwrap();
            staging = dir.parent().unwrap().to_path_buf();
            // Nothing can be renamed into or removed from the destination any more
            fs::set_permissions(&to, fs::Permissions::from_mode(0o500)).unwrap();
            protected = fs::create_dir(to.join("probe")).is_err();
            Ok(())
        });
        fs::set_permissions(&to, fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores the permissions
        if !protected {
            return;
        }

        let error = result.unwrap_err();
        assert!(matches!(error.kind, OperationErrorType::LeftBehind(_)));
        let message = error.to_string();
        let publish = fl!(
            "destination-publish-failed",
            path = to.display().to_string(),
            error = io::Error::from_raw_os_error(libc::EACCES).to_string()
        );
        let left = fl!(
            "temporary-left-behind",
            path = staging.display().to_string()
        );
        assert_eq!(message, format!("{publish}\n{left}"));
        assert!(staging.is_dir());
        assert!(!to.join("out").exists());
    }

    #[test]
    fn placeholder_that_cannot_be_removed_is_reported() {
        let tmp = tempdir().unwrap();
        let from = tmp.path().join("from");
        fs::create_dir(&from).unwrap();
        let to = tmp.path().join("to");
        let _storage = Disconnect::at(Stage::Publish, &to);

        let unpublished = rename_over_reserved(&from, &to).unwrap_err();

        assert_eq!(unpublished.error.raw_os_error(), Some(libc::ENOTCONN));
        assert_eq!(unpublished.placeholder.as_deref(), Some(to.as_path()));
        assert!(from.is_dir());
        assert!(names(&to).is_empty());
    }

    #[test]
    fn renames_never_replace() {
        for rename in [rename_new, rename_over_reserved] {
            let tmp = tempdir().unwrap();
            let from = tmp.path().join("from");
            fs::create_dir(&from).unwrap();
            fs::write(from.join("new"), "new").unwrap();
            let [file, empty, full, link] =
                ["file", "empty", "full", "link"].map(|name| tmp.path().join(name));
            fs::write(&file, "kept").unwrap();
            fs::create_dir(&empty).unwrap();
            fs::create_dir(&full).unwrap();
            fs::write(full.join("old"), "kept").unwrap();
            symlink("missing", &link).unwrap();

            for taken in [&file, &empty, &full, &link] {
                let err = rename(&from, taken).unwrap_err();
                assert_eq!(err.error.kind(), io::ErrorKind::AlreadyExists, "{taken:?}");
            }
            assert_eq!(fs::read_to_string(&file).unwrap(), "kept");
            assert!(names(&empty).is_empty());
            assert_eq!(names(&full), ["old"]);

            rename(&from, &tmp.path().join("free")).unwrap();
            assert_eq!(names(&tmp.path().join("free")), ["new"]);
        }
    }
}
