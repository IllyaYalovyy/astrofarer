use std::fs::Metadata;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime};

use crate::trash::{TrashItem, TrashItemSize};

/// Who owns an item, as far as its location says without further lookups.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Owner<'a> {
    /// A user of this system
    Uid(u32),
    /// What a network location calls the user, who need not exist on this system
    Reported(&'a str),
}

/// The permission bits of `mode` as `ls -l` writes them, such as `rwxr-xr-x`.
pub fn permissions_label(mode: u32) -> String {
    // Set user ID, set group ID and sticky replace the execute bit of their class
    [
        (6, 0o4000, 's', 'S'),
        (3, 0o2000, 's', 'S'),
        (0, 0o1000, 't', 'T'),
    ]
    .into_iter()
    .flat_map(|(shift, special, with_execute, without)| {
        let bits = mode >> shift;
        let execute = match (mode & special != 0, bits & 0o1 != 0) {
            (false, false) => '-',
            (false, true) => 'x',
            (true, true) => with_execute,
            (true, false) => without,
        };
        [
            if bits & 0o4 != 0 { 'r' } else { '-' },
            if bits & 0o2 != 0 { 'w' } else { '-' },
            execute,
        ]
    })
    .collect()
}

#[derive(Clone, Debug)]
pub enum ItemMetadata {
    Path {
        metadata: Metadata,
        children_opt: Option<usize>,
    },
    Trash {
        size: TrashItemSize,
        entry: TrashItem,
    },
    SimpleDir {
        entries: u64,
    },
    SimpleFile {
        size: u64,
    },
    #[cfg(feature = "gvfs")]
    GvfsPath {
        mtime: u64,
        /// Creation time in seconds, if the backend reports one.
        crtime_opt: Option<u64>,
        size_opt: Option<u64>,
        children_opt: Option<usize>,
        is_dir: bool,
        /// Name or number of the owner, if the backend reports one.
        owner_opt: Option<String>,
        /// Unix permission bits, if the backend reports them.
        mode_opt: Option<u32>,
    },
}

impl ItemMetadata {
    pub fn is_dir(&self) -> bool {
        match self {
            Self::Path { metadata, .. } => metadata.is_dir(),
            Self::Trash { size, .. } => match size {
                TrashItemSize::Entries(_) => true,
                TrashItemSize::Bytes(_) => false,
            },
            Self::SimpleDir { .. } => true,
            Self::SimpleFile { .. } => false,
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { is_dir, .. } => *is_dir,
        }
    }

    pub fn modified(&self) -> Option<SystemTime> {
        match self {
            Self::Path { metadata, .. } => metadata.modified().ok(),
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { mtime, .. } => {
                SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(*mtime))
            }
            _ => None,
        }
    }

    /// Creation time, which not every filesystem or location records.
    pub fn created(&self) -> Option<SystemTime> {
        match self {
            Self::Path { metadata, .. } => metadata.created().ok(),
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { crtime_opt, .. } => crtime_opt
                .and_then(|secs| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs))),
            _ => None,
        }
    }

    /// Owner, which not every location reports.
    pub fn owner(&self) -> Option<Owner<'_>> {
        match self {
            #[cfg(unix)]
            Self::Path { metadata, .. } => Some(Owner::Uid(metadata.uid())),
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { owner_opt, .. } => owner_opt.as_deref().map(Owner::Reported),
            _ => None,
        }
    }

    /// Permission bits, including set user ID, set group ID and sticky, which not every
    /// location reports.
    pub fn permissions(&self) -> Option<u32> {
        match self {
            #[cfg(unix)]
            Self::Path { metadata, .. } => Some(metadata.mode() & 0o7777),
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { mode_opt, .. } => mode_opt.map(|mode| mode & 0o7777),
            _ => None,
        }
    }

    pub fn file_size(&self) -> Option<u64> {
        match self {
            Self::Path { metadata, .. } => (!metadata.is_dir()).then_some(metadata.len()),
            Self::Trash { size, .. } => match size {
                TrashItemSize::Bytes(size) => Some(*size),
                TrashItemSize::Entries(_) => None,
            },
            #[cfg(feature = "gvfs")]
            Self::GvfsPath { size_opt, .. } => *size_opt,
            _ => None,
        }
    }

    pub fn children_count(&self) -> Option<&usize> {
        match &self {
            ItemMetadata::Path { children_opt, .. } => children_opt.as_ref(),
            #[cfg(feature = "gvfs")]
            ItemMetadata::GvfsPath { children_opt, .. } => children_opt.as_ref(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::permissions_label;

    #[test]
    fn permissions_are_written_as_ls_does() {
        for (mode, label) in [
            (0o100_644, "rw-r--r--"),
            (0o755, "rwxr-xr-x"),
            (0, "---------"),
            (0o4755, "rwsr-xr-x"),
            (0o2640, "rw-r-S---"),
            (0o1777, "rwxrwxrwt"),
            (0o7000, "--S--S--T"),
        ] {
            assert_eq!(permissions_label(mode), label, "{mode:o}");
        }
    }
}
