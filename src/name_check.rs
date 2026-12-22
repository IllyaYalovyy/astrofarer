//! What the dialogs that ask for a name say about the name typed so far.

use std::path::Path;

use crate::fl;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NameCheck {
    Empty,
    /// `.` or `..`
    Reserved,
    HasSlash,
    Taken {
        by_folder: bool,
    },
    /// Usable, with a hint that the item will be hidden.
    Hidden,
    Fine,
}

impl NameCheck {
    /// Checks `name`, to which `extension` is added, for an item in `parent`. An item being
    /// renamed has the path `own` already, which does not take the name from itself.
    pub(crate) fn of(parent: &Path, name: &str, extension: &str, own: Option<&Path>) -> Self {
        if name.is_empty() {
            return Self::Empty;
        }
        if name == "." || name == ".." {
            return Self::Reserved;
        }
        if name.contains('/') {
            return Self::HasSlash;
        }
        let path = parent.join(format!("{name}{extension}"));
        // A broken link also takes the name
        if own != Some(path.as_path()) && path.symlink_metadata().is_ok() {
            return Self::Taken {
                by_folder: path.is_dir(),
            };
        }
        if name.starts_with('.') {
            Self::Hidden
        } else {
            Self::Fine
        }
    }

    pub(crate) fn allows_the_name(self) -> bool {
        matches!(self, Self::Hidden | Self::Fine)
    }

    /// What to tell under the field where `name` is typed.
    pub(crate) fn note(self, name: &str) -> Option<String> {
        match self {
            Self::Empty | Self::Fine => None,
            Self::Reserved => Some(fl!("name-invalid", filename = name)),
            Self::HasSlash => Some(fl!("name-no-slashes")),
            Self::Taken { by_folder: true } => Some(fl!("folder-already-exists")),
            Self::Taken { by_folder: false } => Some(fl!("file-already-exists")),
            Self::Hidden => Some(fl!("name-hidden")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_name_is_checked_for_its_form_then_for_what_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        fs::write(parent.join("file.txt"), "").unwrap();
        fs::write(parent.join("pack.zip"), "").unwrap();
        fs::create_dir(parent.join("folder")).unwrap();
        std::os::unix::fs::symlink("nowhere", parent.join("broken")).unwrap();
        let own = parent.join("file.txt");

        for (name, extension, own, expected) in [
            ("", ".zip", None, NameCheck::Empty),
            (".", "", None, NameCheck::Reserved),
            ("..", ".zip", None, NameCheck::Reserved),
            ("a/b", "", None, NameCheck::HasSlash),
            ("file.txt", "", None, NameCheck::Taken { by_folder: false }),
            ("pack", ".zip", None, NameCheck::Taken { by_folder: false }),
            ("folder", "", None, NameCheck::Taken { by_folder: true }),
            ("broken", "", None, NameCheck::Taken { by_folder: false }),
            ("file.txt", "", Some(own.as_path()), NameCheck::Fine),
            (".config", "", None, NameCheck::Hidden),
            ("pack", "", None, NameCheck::Fine),
        ] {
            let check = NameCheck::of(parent, name, extension, own);
            assert_eq!(check, expected, "{name}{extension}");
            assert_eq!(
                check.allows_the_name(),
                matches!(expected, NameCheck::Hidden | NameCheck::Fine)
            );
            assert_eq!(
                check.note(name).is_some(),
                !matches!(expected, NameCheck::Empty | NameCheck::Fine)
            );
        }
    }
}
