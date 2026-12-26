//! Stores a file in a TAR archive exactly as long as its entry declares, also while another
//! program writes to it.

use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::Path;

use rustix::fs::SeekFrom;
use rustix::io::Errno;

/// The unit in which TAR lays out its headers and data.
const BLOCK: u64 = 512;

/// Adds the regular `file` to `archive` as `name`, with the length it has now. What is added to it
/// meanwhile is left out. Fails with [`io::ErrorKind::UnexpectedEof`] if it becomes shorter.
///
/// Holes are left out of the archive as GNU sparse entries, which extract as holes again.
pub(super) fn append<W: io::Write>(
    archive: &mut tar::Builder<W>,
    file: &File,
    name: &Path,
) -> io::Result<()> {
    let stat = file.metadata()?;
    let size = stat.len();
    let ranges = data_ranges(file, size);
    let stored = ranges.iter().map(|range| range.end - range.start).sum();

    let mut header = tar::Header::new_gnu();
    header.set_metadata_in_mode(&stat, tar::HeaderMode::Complete);
    let mut more_ranges = Vec::new();
    if stored < size {
        header.set_entry_type(tar::EntryType::GNUSparse);
        header.set_size(stored);
        more_ranges = list_ranges(&mut header, &ranges, size);
    }
    let content = Content {
        file,
        size,
        ranges: ranges.into_iter(),
        current: 0..0,
    };
    archive.append_data(&mut header, name, more_ranges.as_slice().chain(content))
}

/// Where the first `size` bytes of `file` hold data, in whole blocks except at the end. All of it
/// if the drive cannot tell. The allocated blocks are no evidence: some drives report none for a
/// file that has data.
fn data_ranges(file: &File, size: u64) -> Vec<Range<u64>> {
    let everything = || std::iter::once(0..size).collect();
    let mut ranges = Vec::new();
    let mut position = 0;
    while position < size {
        let data = match rustix::fs::seek(file, SeekFrom::Data(position)) {
            Ok(data) if data < size => data,
            Ok(_) | Err(Errno::NXIO) => break,
            Err(_) => return everything(),
        };
        let hole = match rustix::fs::seek(file, SeekFrom::Hole(data)) {
            Ok(hole) if hole > data => hole,
            _ => return everything(),
        };
        // Readers refuse a sparse entry whose data does not fill its blocks
        position = hole.next_multiple_of(BLOCK).min(size);
        ranges.push(data / BLOCK * BLOCK..position);
    }
    ranges
}

/// Lists `ranges` of a file of `size` bytes in `header`, and returns the blocks that have to follow
/// it with those that do not fit.
fn list_ranges(header: &mut tar::Header, ranges: &[Range<u64>], size: u64) -> Vec<u8> {
    let set = |slots: &mut [tar::GnuSparseHeader], ranges: &[Range<u64>]| {
        for (slot, range) in slots.iter_mut().zip(ranges) {
            slot.set_offset(range.start);
            slot.set_length(range.end - range.start);
        }
    };
    // An empty range at the end tells readers of a hole there
    let mut ranges = ranges.to_vec();
    ranges.push(size..size);

    let gnu = header.as_gnu_mut().expect("a GNU header");
    gnu.set_real_size(size);
    let (first, mut rest) = ranges.split_at(ranges.len().min(gnu.sparse.len()));
    set(&mut gnu.sparse, first);
    gnu.set_is_extended(!rest.is_empty());

    let mut blocks = Vec::new();
    while !rest.is_empty() {
        let mut block = tar::GnuExtSparseHeader::new();
        let (listed, left) = rest.split_at(rest.len().min(block.sparse.len()));
        set(&mut block.sparse, listed);
        block.set_is_extended(!left.is_empty());
        blocks.extend_from_slice(block.as_bytes());
        rest = left;
    }
    blocks
}

/// Reads the ranges of a file one after the other, and fails if the file does not reach `size`.
struct Content<'a> {
    file: &'a File,
    size: u64,
    ranges: std::vec::IntoIter<Range<u64>>,
    /// What is left of the range being read.
    current: Range<u64>,
}

impl Read for Content<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            let Some(next) = self.ranges.next() else {
                // Only the length tells that a hole at the end was cut off
                if self.file.metadata()?.len() < self.size {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                return Ok(0);
            };
            self.current = next;
        }
        let left = self.current.end - self.current.start;
        let wanted = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let count = self.file.read_at(&mut buf[..wanted], self.current.start)?;
        if count == 0 && wanted > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.current.start += count as u64;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_written_after_the_size_was_read_is_not_looked_at() {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[1; 100_000], 0).unwrap();

        let settled = 0..50_001;
        assert_eq!(data_ranges(&file, 50_001), std::slice::from_ref(&settled));
    }
}
