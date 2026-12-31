//! What the path bar shows: the folders from the start of a location down to the folder itself.
//!
//! A location starts with the home folder or the innermost mount that holds it, whatever the
//! kind of filesystem.

use std::path::{Path, PathBuf};

use crate::config::Favorite;
use crate::fl;
use crate::item::plain_folder_name;
use crate::location::Location;
use crate::mounter::MounterItem;
use crate::visit::FolderNames;

/// The mounts and bookmarks that the sidebar knows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Places {
    mounts: Vec<(PathBuf, String)>,
    bookmarks: Vec<(PathBuf, String)>,
}

impl Places {
    pub(crate) fn new<'a>(
        favorites: &[Favorite],
        mounter_items: impl IntoIterator<Item = &'a MounterItem>,
    ) -> Self {
        Self {
            mounts: mounter_items
                .into_iter()
                .filter(|item| item.is_mounted())
                .filter_map(|item| Some((item.path()?, item.name())))
                .collect(),
            bookmarks: favorites
                .iter()
                .filter_map(|favorite| Some((favorite.path_opt()?, favorite.display_name()?)))
                .collect(),
        }
    }

    /// Where the path bar starts for `path`.
    fn start_of<'a>(&self, path: &'a Path, home: &Path, system_mounts: &[PathBuf]) -> &'a Path {
        path.ancestors()
            .find(|ancestor| {
                *ancestor == home
                    || self.mounts.iter().any(|(mount, _)| mount == ancestor)
                    || system_mounts.iter().any(|mount| mount == ancestor)
            })
            .or_else(|| path.ancestors().last())
            .unwrap_or(path)
    }

    /// The name of the place at `start`: that of its bookmark, or else of its mount.
    fn start_name(&self, start: &Path, home: &Path, names: &FolderNames) -> String {
        let name_in = |places: &[(PathBuf, String)]| {
            places
                .iter()
                .find(|(path, _)| path == start)
                .map(|(_, name)| name.clone())
        };
        name_in(&self.bookmarks)
            .or_else(|| (start == home).then(|| fl!("home")))
            .or_else(|| name_in(&self.mounts))
            .unwrap_or_else(|| name_of(start, names))
    }

    /// The folders of `location`, innermost first, with their names: those in `names`, or else
    /// what their paths say. Trash and Recents have none.
    pub(crate) fn crumbs(
        &self,
        location: &Location,
        names: &FolderNames,
    ) -> Vec<(Location, String)> {
        self.crumbs_among(location, names, &crate::home_dir(), &system_mounts())
    }

    fn crumbs_among(
        &self,
        location: &Location,
        names: &FolderNames,
        home: &Path,
        system_mounts: &[PathBuf],
    ) -> Vec<(Location, String)> {
        let start = location
            .path_opt()
            .map(|path| self.start_of(path, home, system_mounts).to_path_buf());
        let mut crumbs = Vec::new();
        let mut next = Some(location.clone());
        while let Some(current) = next {
            let is_start = start.is_some() && current.path_opt() == start.as_ref();
            let name = match (&current, current.path_opt()) {
                (_, Some(path)) if is_start => self.start_name(path, home, names),
                (_, Some(path)) => name_of(path, names),
                (Location::Network(_, name, None), None) => name.clone(),
                _ => break,
            };
            next = if is_start { None } else { current.enclosing() };
            crumbs.push((current, name));
        }
        crumbs
    }
}

fn name_of(folder: &Path, names: &FolderNames) -> String {
    let known = names.get(folder).cloned();
    known.unwrap_or_else(|| plain_folder_name(folder))
}

/// Mount points of storage. Temporary and kernel filesystems are parts of the system tree to
/// the user, and the one of GVfs only holds the mounts that the sidebar lists.
#[cfg(target_os = "linux")]
fn system_mounts() -> Vec<PathBuf> {
    use crate::dir_size::{MountKind, mount_kind, mount_points};

    let mounts = std::fs::read("/proc/self/mountinfo").and_then(|bytes| mount_points(&bytes));
    match mounts {
        Ok(mounts) => mounts
            .into_iter()
            .filter(|(_, fs_type)| {
                mount_kind(fs_type) != MountKind::Virtual
                    && !matches!(
                        fs_type.as_str(),
                        "tmpfs" | "ramfs" | "autofs" | "fuse.gvfsd-fuse"
                    )
            })
            .map(|(path, _)| path)
            .collect(),
        Err(err) => {
            log::warn!("failed to get mount info: {err}");
            Vec::new()
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn system_mounts() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
impl Places {
    /// Places for tests, which have no mounter.
    pub(crate) fn of(mounts: &[(&Path, &str)], bookmarks: &[(&Path, &str)]) -> Self {
        let owned = |places: &[(&Path, &str)]| {
            places
                .iter()
                .map(|(path, name)| (path.to_path_buf(), (*name).to_owned()))
                .collect()
        };
        Self {
            mounts: owned(mounts),
            bookmarks: owned(bookmarks),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/user";
    const SFTP: &str = "/run/user/1000/gvfs/sftp:host=nas";

    fn names(places: &Places, location: &Location) -> Vec<String> {
        let system = ["/", "/home", "/mnt/disk", "/home/user/mnt/photos"].map(PathBuf::from);
        let mut names: Vec<_> = places
            .crumbs_among(location, &FolderNames::default(), Path::new(HOME), &system)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        names.reverse();
        names
    }

    fn path_names(places: &Places, path: &str) -> Vec<String> {
        names(places, &Location::Path(path.into()))
    }

    #[test]
    fn every_location_starts_with_its_mount_or_home() {
        let places = Places::of(&[(Path::new(SFTP), "nas")], &[]);
        assert_eq!(
            path_names(&places, "/home/user/Pictures/2026/"),
            ["Home", "Pictures", "2026"]
        );
        assert_eq!(
            path_names(&places, &format!("{SFTP}/home/opc")),
            ["nas", "home", "opc"]
        );
        assert_eq!(path_names(&places, SFTP), ["nas"]);
        assert_eq!(path_names(&places, "/mnt/disk/a"), ["disk", "a"]);
        assert_eq!(
            path_names(&places, "/home/user/mnt/photos/a"),
            ["photos", "a"]
        );
        assert_eq!(path_names(&places, "/home/other"), ["home", "other"]);
        assert_eq!(
            path_names(&places, "/usr/bin"),
            [fl!("filesystem"), "usr".into(), "bin".into()]
        );
        // Only the beginning of a name
        assert_eq!(
            path_names(&places, "/mnt/disk2"),
            [fl!("filesystem"), "mnt".into(), "disk2".into()]
        );
    }

    #[test]
    fn a_bookmark_names_its_mount_but_does_not_cut_the_path() {
        let places = Places::of(
            &[(Path::new(SFTP), "nas")],
            &[
                (Path::new(SFTP), "Backup server"),
                (Path::new("/mnt/disk/work"), "Work"),
                (Path::new("/mnt/disk/"), "Big disk"),
            ],
        );
        assert_eq!(
            path_names(&places, &format!("{SFTP}/home")),
            ["Backup server", "home"]
        );
        assert_eq!(
            path_names(&places, "/mnt/disk/work/a"),
            ["Big disk", "work", "a"]
        );
    }

    #[test]
    fn a_network_location_shows_its_folders_and_keeps_their_uris() {
        let places = Places::of(&[(Path::new(SFTP), "nas")], &[]);
        let location = Location::Network(
            "sftp://nas/srv/My%20Books/".into(),
            "My Books".into(),
            Some(format!("{SFTP}/srv/My Books").into()),
        );
        assert_eq!(names(&places, &location), ["nas", "srv", "My Books"]);
        let crumbs = places.crumbs_among(&location, &FolderNames::default(), Path::new(HOME), &[]);
        assert_eq!(
            crumbs[2].0,
            Location::Network("sftp://nas/".into(), "nas".into(), Some(SFTP.into()))
        );

        let unmounted = Location::Network("smb://nas/share/".into(), "Share".into(), None);
        assert_eq!(names(&places, &unmounted), ["nas", "Share"]);
        assert!(names(&places, &Location::Trash).is_empty());
    }
}
