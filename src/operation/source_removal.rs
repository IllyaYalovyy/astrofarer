// SPDX-License-Identifier: GPL-3.0-only

//! Whether a move may remove a source file once it is at the destination.
//!
//! `source_removal.md` beside this file proves the rule and lists what it assumes of storage.
//! Keep it up to date.

use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

/// What tells whether a source is still the one that was moved. A symlink is not followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceStamp {
    /// Device and inode, where the platform has them.
    identity: (u64, u64),
    len: u64,
    modified: Option<SystemTime>,
}

impl SourceStamp {
    pub(crate) fn of(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self::from_metadata(&metadata))
    }

    pub(crate) fn from_metadata(metadata: &fs::Metadata) -> Self {
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        Self {
            identity,
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }

    pub(crate) fn is_same_file(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

/// How far the destination of a source has come. The stamp is of the source from before.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Commit {
    /// The destination is not in place under its final name.
    #[default]
    Incomplete,
    /// The destination is a hard link to the source, so writes to the source reach it too.
    Linked(SourceStamp),
    /// The source itself was renamed to the destination, which leaves nothing to remove.
    Renamed,
    /// The source stays: it is the destination itself, or a later item of the same move replaced
    /// what was put there.
    Kept,
    /// The destination holds its own copy of the source.
    Copied(SourceStamp),
    /// As `Copied`, and the copy was read back with the same content as the source.
    Verified {
        source: SourceStamp,
        /// Of the copy that was compared
        destination: SourceStamp,
    },
}

/// Whether the source, which now looks like `source`, may be removed. `stopped` is whether the
/// move was cancelled or failed. `copy` is what the verified copy looks like now, if there is
/// one. The caller must have saved the destination to storage.
pub(crate) fn may_remove_source(
    stopped: bool,
    commit: Commit,
    source: SourceStamp,
    copy: Option<SourceStamp>,
) -> bool {
    !stopped
        && match commit {
            Commit::Incomplete | Commit::Renamed | Commit::Kept => false,
            Commit::Linked(linked) => source.is_same_file(&linked),
            Commit::Copied(copied) => source == copied,
            Commit::Verified {
                source: copied,
                destination,
            } => source == copied && copy == Some(destination),
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const STAMP: SourceStamp = SourceStamp {
        identity: (1, 2),
        len: 3,
        modified: Some(SystemTime::UNIX_EPOCH),
    };

    fn changed() -> [SourceStamp; 4] {
        [
            SourceStamp {
                identity: (9, 2),
                ..STAMP
            },
            SourceStamp {
                identity: (1, 9),
                ..STAMP
            },
            SourceStamp { len: 4, ..STAMP },
            SourceStamp {
                modified: Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(1)),
                ..STAMP
            },
        ]
    }

    #[test]
    fn an_unchanged_committed_source_may_be_removed() {
        for commit in [Commit::Linked(STAMP), Commit::Copied(STAMP)] {
            assert!(may_remove_source(false, commit, STAMP, None), "{commit:?}");
        }
    }

    #[test]
    fn a_stopped_move_keeps_the_source() {
        for commit in [Commit::Linked(STAMP), Commit::Copied(STAMP)] {
            assert!(!may_remove_source(true, commit, STAMP, None), "{commit:?}");
        }
    }

    #[test]
    fn an_incomplete_destination_keeps_the_source() {
        assert!(!may_remove_source(false, Commit::default(), STAMP, None));
    }

    #[test]
    fn a_changed_copied_source_is_kept() {
        for source in changed() {
            assert!(
                !may_remove_source(false, Commit::Copied(STAMP), source, None),
                "{source:?}"
            );
        }
    }

    #[test]
    fn a_verified_source_needs_both_files_unchanged() {
        let destination = SourceStamp {
            identity: (5, 6),
            ..STAMP
        };
        let commit = Commit::Verified {
            source: STAMP,
            destination,
        };
        assert!(may_remove_source(false, commit, STAMP, Some(destination)));
        assert!(!may_remove_source(true, commit, STAMP, Some(destination)));
        assert!(!may_remove_source(false, commit, STAMP, None));
        for other in changed() {
            assert!(!may_remove_source(false, commit, other, Some(destination)));
            assert!(!may_remove_source(false, commit, STAMP, Some(other)));
        }
    }

    #[test]
    fn a_linked_source_is_kept_only_when_another_file_took_its_place() {
        for source in changed() {
            // Writing to a linked file writes to the destination as well
            assert_eq!(
                may_remove_source(false, Commit::Linked(STAMP), source, None),
                source.identity == STAMP.identity,
                "{source:?}"
            );
        }
    }
}
