// SPDX-License-Identifier: GPL-3.0-only

//! Reads with a limit, for files that are read only because their folder is shown. Anyone may
//! have made them: they came with a download, an archive or a repository.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// A file that ends where it stated its end when it was opened, and of which no more than a
/// stated amount is read in total, however often a reader goes back. After that amount every
/// read is at the end of the file. Seeking is that of a plain file, also past the end.
pub struct LimitedFile {
    file: File,
    position: u64,
    size: u64,
    left: u64,
}

impl LimitedFile {
    /// How much may still be read.
    #[cfg(test)]
    pub fn left(&self) -> u64 {
        self.left
    }
}

impl Read for LimitedFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let allowed = self.size.saturating_sub(self.position).min(self.left);
        let len = usize::try_from(allowed).map_or(buffer.len(), |max| buffer.len().min(max));
        let read = self.file.read(&mut buffer[..len])?;
        self.position += read as u64;
        self.left -= read as u64;
        Ok(read)
    }
}

impl Seek for LimitedFile {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        self.position = self.file.seek(target)?;
        Ok(self.position)
    }
}

/// Opens the regular file that `path` is or links to, for reading at most `max_read` bytes in
/// total. Some files below `/proc` count as regular and never end, but they state no size.
///
/// Fails without opening anything else, as a pipe or a device can block or never end, and for a
/// file larger than `max_bytes`.
pub fn open(path: &Path, max_bytes: u64, max_read: u64) -> io::Result<LimitedFile> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if metadata.len() > max_bytes {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(LimitedFile {
        file: File::open(path)?,
        position: 0,
        size: metadata.len(),
        left: max_read,
    })
}

/// Reads the whole file at `path` under the conditions of [`open`].
pub fn read(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open(path, max_bytes, max_bytes)?.read_to_end(&mut data)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_file_is_read_up_to_its_stated_size_and_the_stated_amount() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"0123456789").unwrap();
        let open = |max_read| open(file.path(), 10, max_read).unwrap();
        let (mut whole, mut twice) = (open(100), open(14));
        file.as_file().write_all(b"more").unwrap();
        let read = |file: &mut LimitedFile, position| {
            let mut text = String::new();
            assert_eq!(file.seek(SeekFrom::Start(position)).unwrap(), position);
            file.read_to_string(&mut text).unwrap();
            text
        };
        assert_eq!(read(&mut whole, 0), "0123456789");
        assert_eq!(read(&mut whole, 12), "");
        assert_eq!(read(&mut whole, 8), "89");
        assert_eq!(read(&mut twice, 0), "0123456789");
        assert_eq!(read(&mut twice, 2), "2345");
        assert_eq!(read(&mut twice, 0), "");
    }
}
