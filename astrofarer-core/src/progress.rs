//! Byte and file counts of a running operation, shared through the controller.

use std::path::PathBuf;

/// How far a finished copy has been compared with its source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verifying {
    pub bytes_done: u64,
    pub total_bytes: u64,
}

/// How much work an operation has done and how much is left.
///
/// Numbers are only reported when the operation knows them: an operation that cannot
/// know sizes leaves `total_bytes` empty and keeps `bytes_done` at zero, and one that
/// cannot count its files leaves `total_files` empty. `bytes_done` never exceeds a known
/// `total_bytes`, and `files_done` never exceeds a known `total_files`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgressSnapshot {
    /// Bytes processed so far. Zero for operations that do not track bytes.
    pub bytes_done: u64,
    /// Bytes to process in total, when known.
    pub total_bytes: Option<u64>,
    /// Files (or other items) finished so far.
    pub files_done: u64,
    /// Files (or other items) to process in total, when known.
    pub total_files: Option<u64>,
    /// Item being processed right now.
    pub current_path: Option<PathBuf>,
    /// Set while the item is being verified. The counts above leave this work out, so that
    /// each file counts once.
    pub verifying: Option<Verifying>,
}

impl ProgressSnapshot {
    /// Bytes done divided by total bytes, from 0.0 to 1.0.
    ///
    /// Empty unless the total is known and not zero: with nothing to count there is
    /// no byte ratio, and callers fall back to counting files.
    pub fn bytes_fraction(&self) -> Option<f32> {
        match self.total_bytes {
            Some(total) if total > 0 => {
                Some((self.bytes_done.min(total) as f64 / total as f64) as f32)
            }
            _ => None,
        }
    }
}
