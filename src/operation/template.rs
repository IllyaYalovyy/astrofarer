// SPDX-License-Identifier: GPL-3.0-only

//! Creating a file from a template.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::reader::{Controlled, checkpoint};
use super::{Controller, OperationError, unique_path};

/// Copies the contents of `template` into a new file in `to`, named after the template and
/// numbered like a copy when that name is taken. The new file is created exclusively, so a name
/// taken meanwhile, even by a link, moves on to the next number and nothing is replaced. It gets
/// the permissions of any new file, never the template's, and an unfinished copy is removed.
pub(super) fn create(
    template: &Path,
    to: &Path,
    controller: &Controller,
) -> Result<PathBuf, OperationError> {
    checkpoint(controller)?;
    let source = open(template).map_err(|err| OperationError::from_err(err, controller))?;

    let created = RefCell::new(None);
    let path = unique_path(template, to, |path| {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => true,
            result => {
                *created.borrow_mut() = Some(result);
                false
            }
        }
    });
    let mut file = match created.into_inner() {
        Some(result) => result.map_err(|err| OperationError::from_err(err, controller))?,
        None => {
            return Err(OperationError::from_err(
                format!("{} has no name to copy", template.display()),
                controller,
            ));
        }
    };

    if let Err(err) = io::copy(&mut Controlled::new(source, controller.clone()), &mut file) {
        drop(file);
        if let Err(remove_err) = fs::remove_file(&path) {
            log::warn!("failed to remove partial {}: {remove_err}", path.display());
        }
        // A cancellation is reported as such
        checkpoint(controller)?;
        return Err(OperationError::from_err(err, controller));
    }
    Ok(path)
}

/// Opens a template for reading, refusing anything but a regular file.
fn open(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // Not waiting on a FIFO put in a template's place
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ))
    }
}
