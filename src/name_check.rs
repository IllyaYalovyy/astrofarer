//! What the dialogs that ask for a name say about the name typed so far.

use std::path::{Path, PathBuf};

use crate::ask;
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

/// What has a name in a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameHolder {
    Nothing,
    Folder,
    /// Also a broken link
    File,
}

impl NameHolder {
    /// Asks the drive.
    pub(crate) fn of(path: &Path) -> Self {
        if path.symlink_metadata().is_err() {
            Self::Nothing
        } else if path.is_dir() {
            Self::Folder
        } else {
            Self::File
        }
    }

    /// Asks what has `path` in the background, if there is one.
    pub(crate) fn look_up<M: Send + 'static>(
        path: Option<PathBuf>,
        message: impl Fn(PathBuf, Self) -> M + Send + 'static,
    ) -> cosmic::Task<M> {
        path.map_or_else(cosmic::Task::none, |path| {
            ask::ask(
                move || {
                    let holder = Self::of(&path);
                    (path, holder)
                },
                move |(path, holder)| message(path, holder),
            )
        })
    }
}

/// The name typed in a dialog for an item of the folder `parent`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TypedName<'a> {
    pub(crate) parent: &'a Path,
    pub(crate) name: &'a str,
    /// Added to the name
    pub(crate) extension: &'a str,
    /// The path of an item being renamed, which does not take the name from itself
    pub(crate) own: Option<&'a Path>,
}

impl TypedName<'_> {
    /// The path to ask about whether it is taken.
    pub(crate) fn path(&self) -> Option<PathBuf> {
        let path = self.parent.join(format!("{}{}", self.name, self.extension));
        let asks = NameCheck::of(self.name, None).allows_the_name() && self.own != Some(&path);
        asks.then_some(path)
    }
}

/// Finds out whether the name typed in a dialog is taken, without holding the dialog meanwhile.
#[derive(Debug, Default)]
pub(crate) struct NameLookup {
    /// The path typed
    path: Option<PathBuf>,
    /// What has it
    holder: Option<NameHolder>,
    /// The path being asked about, and whether to ask again after that
    asking: Option<(PathBuf, bool)>,
    /// The name was submitted before the answer came
    submitted: bool,
}

impl NameLookup {
    /// Turns to `path`. Returns a path to ask about.
    #[must_use]
    pub(crate) fn turn_to(&mut self, path: Option<PathBuf>) -> Option<PathBuf> {
        self.submitted = false;
        if path == self.path {
            return None;
        }
        self.path = path;
        self.holder = None;
        self.next()
    }

    /// The path to ask about now. In one folder that is one at a time, however fast one types.
    fn next(&mut self) -> Option<PathBuf> {
        let path = self.path.as_ref()?;
        if let Some((asked, again)) = &mut self.asking
            && asked.parent() == path.parent()
        {
            *again = true;
            return None;
        }
        self.asking = Some((path.clone(), false));
        Some(path.clone())
    }

    /// Asks again if the present path is one of `changed`.
    #[must_use]
    pub(crate) fn recheck<'a>(
        &mut self,
        mut changed: impl Iterator<Item = &'a PathBuf>,
    ) -> Option<PathBuf> {
        let path = self.path.as_ref()?;
        changed
            .any(|changed| changed == path)
            .then(|| self.next())?
    }

    /// Takes an answer. Returns a path to ask about next.
    #[must_use]
    pub(crate) fn learn(&mut self, path: &Path, holder: NameHolder) -> Option<PathBuf> {
        if self.path.as_deref() == Some(path) {
            self.holder = Some(holder);
        }
        let (_, again) = self.asking.take_if(|(asked, _)| asked == path)?;
        again.then(|| self.next())?
    }

    pub(crate) fn holder(&self) -> Option<NameHolder> {
        self.holder
    }

    /// Whether a dialog with this name can be completed now. If the answer is still to come,
    /// [`Self::take_submitted`] tells when.
    #[must_use]
    pub(crate) fn submit(&mut self) -> bool {
        self.submitted = self.path.is_some() && self.holder.is_none();
        !self.submitted && matches!(self.holder, None | Some(NameHolder::Nothing))
    }

    /// Whether the name was submitted and has now turned out to be free.
    #[must_use]
    pub(crate) fn take_submitted(&mut self) -> bool {
        self.holder.is_some()
            && std::mem::take(&mut self.submitted)
            && self.holder == Some(NameHolder::Nothing)
    }
}

impl NameCheck {
    /// Checks `name`, which `holder` has. A name still being asked about counts as free.
    pub(crate) fn of(name: &str, holder: Option<NameHolder>) -> Self {
        if name.is_empty() {
            return Self::Empty;
        }
        if name == "." || name == ".." {
            return Self::Reserved;
        }
        if name.contains('/') {
            return Self::HasSlash;
        }
        match holder {
            Some(NameHolder::Folder) => Self::Taken { by_folder: true },
            Some(NameHolder::File) => Self::Taken { by_folder: false },
            _ if name.starts_with('.') => Self::Hidden,
            _ => Self::Fine,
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
            let typed = TypedName {
                parent,
                name,
                extension,
                own,
            };
            let holder = typed.path().map(|path| NameHolder::of(&path));
            let check = NameCheck::of(name, holder);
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

    #[test]
    fn only_the_answer_for_the_present_name_counts() {
        let path = |name: &str| Some(PathBuf::from("/folder").join(name));
        let answer = |lookup: &mut NameLookup, name: &str, holder| {
            lookup.learn(&path(name).unwrap(), holder)
        };
        let mut lookup = NameLookup::default();
        assert_eq!(lookup.turn_to(path("a")), path("a"));
        // One question at a time
        assert_eq!(lookup.turn_to(path("ab")), None);
        assert!(!lookup.submit(), "waits for the answer");
        assert_eq!(answer(&mut lookup, "a", NameHolder::Nothing), path("ab"));
        assert!(!lookup.take_submitted(), "the answer was for another name");
        assert_eq!(answer(&mut lookup, "ab", NameHolder::Nothing), None);
        assert!(lookup.take_submitted());
        assert!(!lookup.take_submitted(), "only once");

        // Typing on withdraws what was submitted, and a taken name is never completed
        assert_eq!(lookup.turn_to(path("abc")), path("abc"));
        assert!(!lookup.submit());
        assert_eq!(lookup.turn_to(path("abcd")), None);
        assert_eq!(
            answer(&mut lookup, "abc", NameHolder::Nothing),
            path("abcd")
        );
        assert_eq!(answer(&mut lookup, "abcd", NameHolder::Folder), None);
        assert!(!lookup.take_submitted());
        assert!(!lookup.submit());

        // It is asked again once something happens to the file
        let changed = [path("abcd").unwrap()];
        assert_eq!(lookup.recheck([].iter()), None);
        assert_eq!(lookup.recheck(changed.iter()), path("abcd"));
        assert_eq!(answer(&mut lookup, "abcd", NameHolder::Nothing), None);
        assert!(lookup.submit());

        // A silent folder does not hold a dialog for another one
        assert_eq!(lookup.turn_to(path("silent")), path("silent"));
        let other = Some(PathBuf::from("/other/name"));
        assert_eq!(lookup.turn_to(other.clone()), other);
    }
}
