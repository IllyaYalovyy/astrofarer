// SPDX-License-Identifier: GPL-3.0-only

//! Reading a copy back against its source.

use crate::fl;
use compio::BufResult;
use compio::buf::{IntoInner, IoBuf};
use compio::fs::{File, OpenOptions};
use compio::io::{AsyncReadAt, AsyncReadAtExt};
use std::fs;
use std::io;
use std::path::Path;

use super::{Controller, ControllerState};

/// Bytes of each file held at a time.
const CHUNK: usize = 128 * 1024;

/// Why two files could not be compared to the end.
#[derive(Debug)]
pub(super) enum Interrupted {
    Source(io::Error),
    Copy(io::Error),
    /// Cancelled or failed through the controller
    Stopped(ControllerState),
}

/// Open a regular file. A link or pipe found in its place is refused: a link could lead the
/// copy back to the source.
async fn open(path: &Path) -> io::Result<File> {
    let not_a_file = || io::Error::other(fl!("not-a-regular-file"));
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(not_a_file());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    options.custom_flags(libc::O_NOFOLLOW);
    let file = options.open(path).await?;
    if !file.metadata().await?.is_file() {
        return Err(not_a_file());
    }
    Ok(file)
}

/// Ask for the cached data of `file`, which must have been saved, to be forgotten, so that it
/// is read from storage again. Only advice: not every filesystem follows it.
pub(super) fn forget_cached(file: &impl std::os::fd::AsFd) {
    #[cfg(target_os = "linux")]
    let _ = rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed);
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

/// Whether `copy` holds exactly the bytes of `source`. Both are streamed a chunk at a time, and
/// the controller can pause or stop between chunks. `on_progress` gets the bytes compared so far
/// after each chunk.
pub(super) async fn same_content(
    source: &Path,
    copy: &Path,
    controller: &Controller,
    mut on_progress: impl FnMut(u64),
) -> Result<bool, Interrupted> {
    #[cfg(test)]
    tamper::before_comparing(copy);

    let source = open(source).await.map_err(Interrupted::Source)?;
    let copy = open(copy).await.map_err(Interrupted::Copy)?;
    forget_cached(&copy);

    let mut expected = vec![0u8; CHUNK];
    let mut found = vec![0u8; CHUNK];
    let mut pos = 0;
    loop {
        controller.check().await.map_err(Interrupted::Stopped)?;

        let BufResult(read, buf) = source.read_at(expected, pos).await;
        expected = buf;
        let count = read.map_err(Interrupted::Source)?;
        if count == 0 {
            // The copy has to end here too
            let BufResult(read, _) = copy.read_at(found, pos).await;
            return Ok(read.map_err(Interrupted::Copy)? == 0);
        }

        let BufResult(read, slice) = copy.read_exact_at(found.slice(..count), pos).await;
        found = slice.into_inner();
        match read {
            Ok(()) if expected[..count] == found[..count] => {}
            Ok(()) => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(err) => return Err(Interrupted::Copy(err)),
        }
        pos += count as u64;
        on_progress(pos);

        #[cfg(test)]
        super::reader::throttle::wait_async(controller).await;
    }
}

/// Lets a test change a finished copy before it is compared.
#[cfg(test)]
pub(crate) mod tamper {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    type Change = Arc<dyn Fn(&Path) + Send + Sync>;

    static CHANGES: Mutex<Vec<(PathBuf, Change)>> = Mutex::new(Vec::new());

    fn changes() -> MutexGuard<'static, Vec<(PathBuf, Change)>> {
        CHANGES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `change` on each copy inside a folder until this is dropped.
    pub(crate) struct Tamper(PathBuf);

    impl Tamper {
        pub(crate) fn in_dir(dir: &Path, change: impl Fn(&Path) + Send + Sync + 'static) -> Self {
            changes().push((dir.to_path_buf(), Arc::new(change)));
            Self(dir.to_path_buf())
        }
    }

    impl Drop for Tamper {
        fn drop(&mut self) {
            changes().retain(|(dir, _)| *dir != self.0);
        }
    }

    pub(super) fn before_comparing(copy: &Path) {
        let change = changes()
            .iter()
            .find(|(dir, _)| copy.starts_with(dir))
            .map(|(_, change)| change.clone());
        if let Some(change) = change {
            change(copy);
        }
    }

    /// Change one byte in the middle of `path`, keeping its length and modification time, so
    /// that only reading it can tell.
    pub(crate) fn flip_a_byte(path: &Path) {
        use std::os::unix::fs::FileExt;
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let metadata = file.metadata().unwrap();
        let mut byte = [0];
        file.read_exact_at(&mut byte, metadata.len() / 2).unwrap();
        file.write_all_at(&[byte[0] ^ 1], metadata.len() / 2)
            .unwrap();
        file.set_modified(metadata.modified().unwrap()).unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use test_log::test;

    #[test(compio::test)]
    async fn only_identical_content_is_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, copy) = (tmp.path().join("source"), tmp.path().join("copy"));
        // More than two chunks, ending part way into one
        let data: Vec<u8> = (0..CHUNK * 2 + 7).map(|i| i as u8).collect();
        let controller = Controller::default();
        fs::write(&source, &data).unwrap();

        let mut other_start = data.clone();
        other_start[0] ^= 1;
        let mut other_end = data.clone();
        *other_end.last_mut().unwrap() ^= 1;
        let cases = [
            (data.clone(), true),
            (other_start, false),
            (other_end, false),
            (data[..data.len() - 1].to_vec(), false),
            (data[..CHUNK].to_vec(), false),
            ([data.as_slice(), b"x"].concat(), false),
            (Vec::new(), false),
        ];
        for (content, same) in cases {
            fs::write(&copy, &content).unwrap();
            assert_eq!(
                same_content(&source, &copy, &controller, |_| ())
                    .await
                    .unwrap(),
                same,
                "copy of {} bytes",
                content.len()
            );
        }

        fs::write(&source, b"").unwrap();
        fs::write(&copy, b"").unwrap();
        assert!(
            same_content(&source, &copy, &controller, |_| ())
                .await
                .unwrap()
        );
    }

    /// Following it would compare the source with itself.
    #[test(compio::test)]
    async fn a_link_to_the_source_is_not_its_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, copy) = (tmp.path().join("source"), tmp.path().join("copy"));
        fs::write(&source, "content").unwrap();
        std::os::unix::fs::symlink(&source, &copy).unwrap();

        let result = same_content(&source, &copy, &Controller::default(), |_| ()).await;

        assert!(matches!(result, Err(Interrupted::Copy(_))), "{result:?}");
    }
}
