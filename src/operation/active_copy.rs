// SPDX-License-Identifier: GPL-3.0-only

//! Private staging for large copies during the lifetime of the running operation.

use std::fs::{self, File, FileTimes, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::destination;

/// Size above which a new copy is staged under a private name.
const LARGE_COPY: u64 = 64 * 1024 * 1024;

/// Holds the public name while writing a complete copy beside it.
pub(super) struct ActiveCopy {
    destination: PathBuf,
    placeholder: Metadata,
    partial: PathBuf,
    file: File,
    source: Metadata,
}

impl ActiveCopy {
    /// Reserve the target and create its private staging file.
    pub(super) fn create(
        destination: &Path,
        source: Metadata,
        touched: &mut bool,
    ) -> io::Result<Self> {
        let folder = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let held = File::create_new(destination);
        *touched |= held.is_ok() || held.as_ref().is_err_and(destination::unanswered);
        let held = held?;
        let placeholder = held.metadata()?;
        let result = tempfile::Builder::new()
            .prefix(".astrofarer-")
            .suffix(".part")
            .tempfile_in(folder)
            .and_then(|file| file.keep().map_err(|err| err.error));
        match result {
            Ok((file, partial)) => Ok(Self {
                destination: destination.to_owned(),
                placeholder,
                partial,
                file,
                source,
            }),
            Err(err) => {
                let _ = destination::remove_own(destination, |there| {
                    same_placeholder(&placeholder, there)
                });
                Err(err)
            }
        }
    }

    /// Path to the file being written.
    pub(super) fn partial(&self) -> &Path {
        &self.partial
    }

    /// The reserved public name.
    pub(super) fn destination(&self) -> &Path {
        &self.destination
    }

    fn is_partial(&self, metadata: &Metadata) -> bool {
        self.file
            .metadata()
            .is_ok_and(|file| file.dev() == metadata.dev() && file.ino() == metadata.ino())
    }

    /// Save and publish the staged file only if the held name is still ours.
    pub(super) async fn publish(&self) -> io::Result<()> {
        let file = self.file.try_clone()?;
        let source = self.source.clone();
        let partial = self.partial.clone();
        let target = self.destination.clone();
        let placeholder = self.placeholder.clone();
        compio::runtime::spawn_blocking(move || {
            if let Err(err) = file.set_permissions(source.permissions()) {
                log::warn!("failed to set permissions for {}: {err}", target.display());
            }
            let mut times = FileTimes::new();
            if let Ok(modified) = source.modified() {
                times = times.set_modified(modified);
            }
            if let Ok(accessed) = source.accessed() {
                times = times.set_accessed(accessed);
            }
            if let Err(err) = file.set_times(times) {
                log::warn!("failed to set times for {}: {err}", target.display());
            }
            file.sync_all()?;
            let meta = file.metadata()?;
            let there = fs::symlink_metadata(&partial)?;
            if (meta.dev(), meta.ino()) != (there.dev(), there.ino()) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            match destination::exchange(&partial, &target) {
                Ok(()) => {
                    if fs::symlink_metadata(&partial)
                        .is_ok_and(|there| same_placeholder(&placeholder, &there))
                    {
                        fs::remove_file(&partial)?;
                    } else {
                        destination::exchange(&partial, &target)?;
                        return Err(io::ErrorKind::AlreadyExists.into());
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    destination::publish_noclobber(&partial, &target)?;
                }
                Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                    if fs::symlink_metadata(&target)
                        .is_ok_and(|there| same_placeholder(&placeholder, &there))
                    {
                        fs::rename(&partial, &target)?;
                    } else {
                        destination::publish_noclobber(&partial, &target)?;
                    }
                }
                Err(err) => return Err(err),
            }
            // The copy batch saves its destination directories after all files are published.
            Ok(())
        })
        .await
        .map_err(|_| io::Error::other("publishing the copy stopped"))?
    }

    /// Remove only files still belonging to this copy.
    pub(super) fn discard(&self) -> Result<(), PathBuf> {
        // The staging name is private to this job. Deleting it must not depend on support
        // for atomic no-replace rename, which is only needed for the public name.
        let partial = match fs::symlink_metadata(&self.partial) {
            Ok(there) if self.is_partial(&there) => fs::remove_file(&self.partial),
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
        .map_err(|err| {
            log::warn!("failed to remove {}: {err}", self.partial.display());
            self.partial.clone()
        });
        let held = destination::remove_own(&self.destination, |there| {
            same_placeholder(&self.placeholder, there)
        });
        partial.and(held)
    }
}

fn same_placeholder(expected: &Metadata, there: &Metadata) -> bool {
    there.is_file()
        && (
            expected.dev(),
            expected.ino(),
            expected.len(),
            expected.mtime(),
            expected.mtime_nsec(),
        ) == (
            there.dev(),
            there.ino(),
            there.len(),
            there.mtime(),
            there.mtime_nsec(),
        )
}

/// Whether the copy needs a private staging file.
pub(super) fn large_copy(_to: &Path, len: u64) -> bool {
    #[cfg(test)]
    if SMALL_FIXTURES
        .lock()
        .unwrap()
        .iter()
        .any(|folder| _to.starts_with(folder))
    {
        return len >= 256 * 1024;
    }
    len >= LARGE_COPY
}

#[cfg(test)]
static SMALL_FIXTURES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Enables staging for small fixtures without increasing test storage.
#[cfg(test)]
pub(crate) struct SmallFixture(PathBuf);

#[cfg(test)]
impl SmallFixture {
    /// Use the smaller threshold below this disposable destination.
    pub(crate) fn new(folder: &Path) -> Self {
        SMALL_FIXTURES.lock().unwrap().push(folder.to_owned());
        Self(folder.to_owned())
    }
}

#[cfg(test)]
impl Drop for SmallFixture {
    fn drop(&mut self) {
        SMALL_FIXTURES
            .lock()
            .unwrap()
            .retain(|folder| folder != &self.0);
    }
}
