// SPDX-License-Identifier: GPL-3.0-only

//! The saved record of how far the copy of a regular file got, so that it can be continued.
//!
//! The data goes into a private partial file beside the destination. The record, kept in a local
//! folder, names the source and the partial file and how many bytes of it are confirmed.
//!
//! A record never claims more than the partial file holds: the data is saved to storage before
//! the record that counts it, the record is replaced in one step, and [`Checkpoint::resume`]
//! checks both files again. A process stopped while saving leaves the previous record. One
//! stopped inside [`Checkpoint::create`] can leave empty files behind.

// Copies do not make checkpoints yet: partial files are only worth keeping once they are resumed.
#![cfg_attr(not(test), expect(dead_code))]

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// First field of a record. The number changes with the fields.
const HEADER: &str = "astrofarer-copy-checkpoint 1";

/// What tells whether a source is still the one that was being copied. A device number that
/// changed, as after some remounts, also counts as a different source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceIdentity {
    device: u64,
    inode: u64,
    len: u64,
    modified: i64,
    modified_nanos: i64,
}

impl SourceIdentity {
    /// A symlink is not followed, and only a regular file has an identity.
    fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: metadata.mtime(),
            modified_nanos: metadata.mtime_nsec(),
        })
    }
}

#[derive(Debug)]
pub(crate) struct Checkpoint {
    record: PathBuf,
    source: PathBuf,
    source_identity: SourceIdentity,
    partial: PathBuf,
    /// Device and inode, so that another file under the same name is not taken for it
    partial_identity: (u64, u64),
    confirmed: u64,
}

impl Checkpoint {
    /// Starts the copy of `source` into `destination_dir`: creates an empty partial file there,
    /// readable only by its owner, and a record in `store` that confirms none of it.
    ///
    /// The source is identified now, so call this before reading it.
    pub(crate) fn create(
        store: &Path,
        source: &Path,
        destination_dir: &Path,
    ) -> io::Result<(Self, File)> {
        let source = std::path::absolute(source)?;
        let source_identity = SourceIdentity::of(&source)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(store)?;

        // Both are removed again if the record cannot be saved
        let partial = tempfile::Builder::new()
            .prefix(".astrofarer-")
            .suffix(".part")
            .tempfile_in(std::path::absolute(destination_dir)?)?;
        let record = tempfile::Builder::new()
            .suffix(".checkpoint")
            .tempfile_in(std::path::absolute(store)?)?;

        let metadata = partial.as_file().metadata()?;
        let checkpoint = Self {
            record: record.path().to_path_buf(),
            source,
            source_identity,
            partial: partial.path().to_path_buf(),
            partial_identity: (metadata.dev(), metadata.ino()),
            confirmed: 0,
        };
        checkpoint.save(0)?;

        record.into_temp_path().keep()?;
        let (file, _) = partial.keep()?;
        Ok((checkpoint, file))
    }

    /// Reads the record at `record`. What it claims is only given out by [`Self::resume`].
    pub(crate) fn load(record: &Path) -> io::Result<Self> {
        let bytes = fs::read(record)?;
        Self::decode(record, &bytes).ok_or_else(|| invalid("damaged copy checkpoint"))
    }

    /// Where the record is, to [`Self::load`] it again.
    pub(crate) fn record(&self) -> &Path {
        &self.record
    }

    /// The partial file, open for writing, and how many of its first bytes are those of the
    /// source. Anything after them is to be written again.
    ///
    /// Fails, changing nothing, if the source or the partial file is gone or is not what the
    /// record describes.
    pub(crate) fn resume(&self) -> io::Result<(File, u64)> {
        if SourceIdentity::of(&self.source)? != self.source_identity {
            return Err(invalid("the source of the copy has changed"));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.partial)?;
        self.check_partial(&file, self.confirmed)?;
        Ok((file, self.confirmed))
    }

    /// Saves `file`, the partial file, to storage and then records that its first `offset` bytes
    /// are copied. On failure the record confirms either what it did before or `offset`.
    pub(crate) fn confirm(&mut self, file: &File, offset: u64) -> io::Result<()> {
        file.sync_all()?;
        self.check_partial(file, offset)?;
        self.save(offset)?;
        self.confirmed = offset;
        Ok(())
    }

    /// Removes the partial file and the record. A file that took the place of the partial one is
    /// left alone. Can be called again if it fails.
    pub(crate) fn discard(&self) -> io::Result<()> {
        // The record goes last, so that a partial file is never left without one
        match fs::symlink_metadata(&self.partial) {
            Ok(metadata) if (metadata.dev(), metadata.ino()) == self.partial_identity => {
                fs::remove_file(&self.partial)?;
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        match fs::remove_file(&self.record) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    fn check_partial(&self, file: &File, offset: u64) -> io::Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || (metadata.dev(), metadata.ino()) != self.partial_identity {
            return Err(invalid("not the partial file of this copy"));
        }
        if metadata.len() < offset {
            return Err(invalid("the partial file is shorter than the copied bytes"));
        }
        Ok(())
    }

    /// Replaces the record by one confirming `offset` bytes.
    fn save(&self, offset: u64) -> io::Result<()> {
        let folder = self
            .record
            .parent()
            .ok_or_else(|| invalid("checkpoint without a folder"))?;
        let mut staged = tempfile::NamedTempFile::new_in(folder)?;
        staged.write_all(&self.encode(offset))?;
        staged.as_file().sync_all()?;
        staged.persist(&self.record)?;
        File::open(folder)?.sync_all()
    }

    /// Every field ends with a NUL byte, which no path contains, so a cut off record shows.
    fn encode(&self, offset: u64) -> Vec<u8> {
        let source = &self.source_identity;
        let numbers = [
            source.device.to_string(),
            source.inode.to_string(),
            source.len.to_string(),
            source.modified.to_string(),
            source.modified_nanos.to_string(),
            self.partial_identity.0.to_string(),
            self.partial_identity.1.to_string(),
            offset.to_string(),
        ];
        let mut bytes = Vec::new();
        for field in [
            HEADER.as_bytes(),
            self.source.as_os_str().as_bytes(),
            self.partial.as_os_str().as_bytes(),
        ]
        .into_iter()
        .chain(numbers.iter().map(String::as_bytes))
        {
            bytes.extend_from_slice(field);
            bytes.push(0);
        }
        bytes
    }

    fn decode(record: &Path, bytes: &[u8]) -> Option<Self> {
        fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
            std::str::from_utf8(field).ok()?.parse().ok()
        }
        let path = |field: &[u8]| PathBuf::from(OsStr::from_bytes(field));

        let fields: Vec<&[u8]> = bytes.strip_suffix(&[0])?.split(|&byte| byte == 0).collect();
        let [
            header,
            source,
            partial,
            device,
            inode,
            len,
            modified,
            modified_nanos,
            partial_device,
            partial_inode,
            confirmed,
        ] = fields[..]
        else {
            return None;
        };
        if header != HEADER.as_bytes() {
            return None;
        }
        Some(Self {
            record: record.to_path_buf(),
            source: path(source),
            source_identity: SourceIdentity {
                device: number(device)?,
                inode: number(inode)?,
                len: number(len)?,
                modified: number(modified)?,
                modified_nanos: number(modified_nanos)?,
            },
            partial: path(partial),
            partial_identity: (number(partial_device)?, number(partial_inode)?),
            confirmed: number(confirmed)?,
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{FileExt, PermissionsExt};

    struct Fixture {
        _root: tempfile::TempDir,
        store: PathBuf,
        source: PathBuf,
        destination: PathBuf,
        data: Vec<u8>,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        // Not valid UTF-8, as names on disk may be
        let source = root.path().join(OsStr::from_bytes(b"source \xff\n.bin"));
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &data).unwrap();
        Fixture {
            store: root.path().join("state/checkpoints"),
            source,
            destination,
            data,
            _root: root,
        }
    }

    impl Fixture {
        fn create(&self) -> (Checkpoint, File) {
            Checkpoint::create(&self.store, &self.source, &self.destination).unwrap()
        }

        /// A checkpoint confirming the first 1000 bytes.
        fn interrupted(&self) -> (Checkpoint, File) {
            let (mut checkpoint, file) = self.create();
            file.write_all_at(&self.data[..1000], 0).unwrap();
            checkpoint.confirm(&file, 1000).unwrap();
            (checkpoint, file)
        }
    }

    fn reload(checkpoint: &Checkpoint) -> io::Result<(File, u64)> {
        Checkpoint::load(checkpoint.record())?.resume()
    }

    fn entries(dir: &Path) -> usize {
        fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn a_reopened_checkpoint_continues_the_copy() {
        let fixture = fixture();
        let record = {
            let (checkpoint, file) = fixture.interrupted();
            // Written but not confirmed when the copy stopped
            file.write_all_at(&[0xee; 500], 1000).unwrap();
            checkpoint.record().to_path_buf()
        };

        let mut checkpoint = Checkpoint::load(&record).unwrap();
        let (file, offset) = checkpoint.resume().unwrap();
        assert_eq!(offset, 1000);
        let start = offset as usize;
        file.write_all_at(&fixture.data[start..], offset).unwrap();
        checkpoint
            .confirm(&file, fixture.data.len() as u64)
            .unwrap();

        assert_eq!(reload(&checkpoint).unwrap().1, fixture.data.len() as u64);
        assert_eq!(fs::read(&checkpoint.partial).unwrap(), fixture.data);
        assert_eq!(fs::read(&fixture.source).unwrap(), fixture.data);
    }

    #[test]
    fn the_partial_file_and_the_record_are_private() {
        let fixture = fixture();
        let (checkpoint, _file) = fixture.create();

        assert_eq!(checkpoint.partial.parent(), Some(&*fixture.destination));
        let name = checkpoint.partial.file_name().unwrap().as_bytes();
        assert!(name.starts_with(b"."));
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&checkpoint.partial), 0o600);
        assert_eq!(mode(checkpoint.record()), 0o600);
        assert_eq!(mode(&fixture.store), 0o700);
        assert_eq!(reload(&checkpoint).unwrap().1, 0);
    }

    #[test]
    fn bytes_beyond_the_partial_file_are_not_confirmed() {
        let fixture = fixture();
        let (mut checkpoint, file) = fixture.interrupted();

        assert!(checkpoint.confirm(&file, 1001).is_err());
        assert_eq!(reload(&checkpoint).unwrap().1, 1000);
        assert_eq!(checkpoint.resume().unwrap().1, 1000);

        // Another file cannot stand in for the partial one, however long
        let other = File::open(&fixture.source).unwrap();
        assert!(checkpoint.confirm(&other, 2000).is_err());
        assert_eq!(reload(&checkpoint).unwrap().1, 1000);
    }

    #[test]
    fn a_shortened_replaced_or_missing_partial_file_is_not_resumed() {
        let fixture = fixture();
        let (checkpoint, file) = fixture.interrupted();

        file.set_len(999).unwrap();
        assert!(reload(&checkpoint).is_err());
        file.set_len(1000).unwrap();
        assert!(reload(&checkpoint).is_ok());

        let moved = fixture.destination.join("moved");
        fs::rename(&checkpoint.partial, &moved).unwrap();
        assert!(reload(&checkpoint).is_err());
        std::os::unix::fs::symlink(&moved, &checkpoint.partial).unwrap();
        assert!(reload(&checkpoint).is_err());
        fs::remove_file(&checkpoint.partial).unwrap();
        fs::write(&checkpoint.partial, &fixture.data).unwrap();
        assert!(reload(&checkpoint).is_err());

        checkpoint.discard().unwrap();
        assert_eq!(fs::read(&checkpoint.partial).unwrap(), fixture.data);
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn a_changed_source_is_not_resumed_and_its_checkpoint_can_be_discarded() {
        let fixture = fixture();
        let (checkpoint, _file) = fixture.interrupted();

        fs::write(&fixture.source, b"new contents").unwrap();
        assert!(reload(&checkpoint).is_err());
        fs::remove_file(&fixture.source).unwrap();
        assert!(reload(&checkpoint).is_err());
        assert_eq!(entries(&fixture.destination), 1);

        let loaded = Checkpoint::load(checkpoint.record()).unwrap();
        loaded.discard().unwrap();
        loaded.discard().unwrap();
        assert_eq!(entries(&fixture.destination), 0);
        assert_eq!(entries(&fixture.store), 0);
    }

    #[test]
    fn a_cut_off_record_is_refused_and_an_unfinished_save_is_ignored() {
        let fixture = fixture();
        let (checkpoint, _file) = fixture.interrupted();
        let saved = fs::read(checkpoint.record()).unwrap();

        // What a process stopped before replacing the record leaves beside it
        fs::write(fixture.store.join(".tmpLeft"), &saved[..saved.len() / 2]).unwrap();
        assert_eq!(reload(&checkpoint).unwrap().1, 1000);

        for len in 0..saved.len() {
            fs::write(checkpoint.record(), &saved[..len]).unwrap();
            assert!(Checkpoint::load(checkpoint.record()).is_err(), "{len}");
        }
    }

    #[test]
    fn only_a_regular_file_gets_a_checkpoint() {
        let fixture = fixture();
        let link = fixture.destination.with_file_name("link");
        std::os::unix::fs::symlink(&fixture.source, &link).unwrap();

        for source in [&link, &fixture.destination] {
            assert!(Checkpoint::create(&fixture.store, source, &fixture.destination).is_err());
        }
        assert_eq!(entries(&fixture.destination), 0);
    }
}
