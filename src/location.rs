use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{self, PathBuf};
use std::time::Instant;
use std::{fmt, fs};

use serde::{Deserialize, Serialize};

use crate::clipboard;
use crate::config::IconSizes;
use crate::fl;
use crate::item::{Item, item_from_path, plain_folder_name};
use crate::mounter::MOUNTERS;
use crate::scan::{scan_network, scan_path, scan_recents};
use crate::trash::{Trash, TrashExt};

#[derive(Clone, Debug)]
pub struct EditLocation {
    pub location: Location,
    pub completions: Option<Vec<(String, PathBuf)>>,
    pub selected: Option<usize>,
}

impl EditLocation {
    /// The location typed or the completion selected.
    pub fn resolve(&self) -> Option<Location> {
        let Some(selected) = self.selected else {
            return Some(self.location.clone());
        };
        let (_, path) = self.completions.as_ref()?.get(selected)?;
        Some(self.location.with_path(path.clone()))
    }

    /// Where Enter leads. Asks the drive or the server.
    pub(crate) fn submit(mut self) -> Option<Location> {
        let typed_opt = match &self.location {
            Location::Path(path) => path.to_str().map(str::to_string),
            Location::Network(uri, ..) => Some(uri.clone()),
            _ => None,
        };
        let mut typed_uri = false;
        if let Some(typed) = typed_opt {
            match typed.trim().parse::<url::Url>() {
                Ok(url) if url.scheme() != "file" && url.has_host() => {
                    let uri = url.as_str().to_string();
                    self = Location::Network(uri.clone(), uri, None).normalize().into();
                    typed_uri = true;
                }
                Err(_) if matches!(self.location, Location::Network(..)) => {
                    self = Location::Path(PathBuf::from(typed)).normalize().into();
                }
                _ => {}
            }
        }

        let Location::Network(uri, ..) = &self.location else {
            // Select first completion if current location does not exist
            if self.selected.is_none()
                && self
                    .completions
                    .as_ref()
                    .is_some_and(|list| !list.is_empty())
                && self.location.path_opt().is_some_and(|path| !path.exists())
            {
                self.selected = Some(0);
            }
            return self.resolve();
        };
        let known = MOUNTERS
            .values()
            .find_map(|mounter| mounter.dir_info(uri))
            .map(|(uri, display_name, path_opt)| Location::Network(uri, display_name, path_opt));
        known.or_else(|| typed_uri.then_some(self.location))
    }

    pub fn select(&mut self, forwards: bool) {
        if let Some(completions) = &self.completions {
            if completions.is_empty() {
                self.selected = None;
            } else {
                let mut selected = if forwards {
                    self.selected.and_then(|x| x.checked_add(1)).unwrap_or(0)
                } else {
                    self.selected
                        .and_then(|x| x.checked_sub(1))
                        .unwrap_or(completions.len() - 1)
                };
                if selected >= completions.len() {
                    selected = 0;
                }
                self.selected = Some(selected);

                if completions.len() == 1
                    && let Some(resolved) = self.resolve()
                {
                    self.location = resolved;
                    self.selected = None;
                }
            }
        } else {
            self.selected = None;
        }
    }
}

impl From<Location> for EditLocation {
    fn from(location: Location) -> Self {
        Self {
            location,
            completions: None,
            selected: None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Location {
    Network(String, String, Option<PathBuf>),
    Path(PathBuf),
    Recents,
    Search(SearchLocation, String, bool, Instant),
    Trash,
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(uri, ..) => write!(f, "{uri}"),
            Self::Path(path) => write!(f, "{}", path.display()),
            Self::Recents => write!(f, "recents"),
            Self::Search(location, term, ..) => {
                write!(f, "search {} for {}", location, term)
            }
            Self::Trash => write!(f, "trash"),
        }
    }
}

impl Location {
    /// The one spelling of this location: links resolved, and folders with a trailing slash. Asks
    /// the drive.
    pub fn normalize(&self) -> Self {
        if let Location::Network(..) = self {
            self.as_folder()
        } else if let Some(mut path) = self.path_opt().cloned() {
            if let Ok(canonical) = fs::canonicalize(&path) {
                path = canonical;
            }
            // Add trailing slash if location is a directory
            if path.is_dir() {
                path.push("");
            }
            self.with_path(path)
        } else {
            self.clone()
        }
    }

    /// The folder that is listed or searched.
    fn folder(&self) -> Option<&PathBuf> {
        match self {
            Self::Path(path) | Self::Search(SearchLocation::Path(path), ..) => Some(path),
            _ => None,
        }
    }

    /// Whether both list or search the same folder.
    pub(crate) fn is_same_folder(&self, other: &Self) -> bool {
        self.folder().is_some() && self.folder() == other.folder()
    }

    /// This location with the trailing slash of a folder. Unlike [`Self::normalize`] it asks
    /// nothing from the drive.
    pub(crate) fn as_folder(&self) -> Self {
        match self {
            Self::Network(uri, ..) if !uri.ends_with('/') => self.with_uri(format!("{uri}/")),
            Self::Path(path) | Self::Search(SearchLocation::Path(path), ..) => {
                self.with_path(path.join(""))
            }
            _ => self.clone(),
        }
    }

    /// Whether `other` searches the same place for another term.
    pub(crate) fn is_refined_by(&self, other: &Self) -> bool {
        self.is_same_search_scope(other)
            && matches!((self, other), (Self::Search(_, a, ..), Self::Search(_, b, ..)) if a != b)
    }

    /// Whether both are searches in the same place, whatever their terms.
    pub(crate) fn is_same_search_scope(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Search(a, ..), Self::Search(b, ..)) if a == b)
    }

    /// Whether both show the same: one place, searched for one term if at all. A search that is
    /// run again is a new location, but the same view.
    pub(crate) fn is_same_view(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Search(a, term, ..), Self::Search(b, other_term, ..)) => {
                a == b && term == other_term
            }
            _ => self == other,
        }
    }

    /// The folder that holds this one, or the same search in it. Asks nothing from the disk.
    pub(crate) fn enclosing(&self) -> Option<Self> {
        let Self::Network(uri, _, path_opt) = self else {
            return Some(self.with_path(self.path_opt()?.parent()?.to_path_buf()));
        };
        let uri_opt = split_uri(uri);
        let Some(path) = path_opt else {
            let (parent, _) = uri_opt?;
            let name = uri_name(&parent);
            return Some(Self::Network(parent, name, None));
        };
        let parent = path.parent()?.to_path_buf();
        // The path of a mount has no counterpart in its URI, so above it they part
        match uri_opt {
            Some((uri, name)) if path.file_name() == Some(name.as_os_str()) => {
                let name = uri_name(&uri);
                Some(Self::Network(uri, name, Some(parent)))
            }
            _ => Some(Self::Path(parent)),
        }
    }

    /// The path of the folder as text, or its URI if it has no path.
    pub(crate) fn path_text(&self) -> Option<String> {
        match (self, self.path_opt()) {
            // Collecting the components drops the trailing slash of a normalized folder
            (_, Some(path)) => {
                let path: PathBuf = path.components().collect();
                Some(clipboard::path_text(&path).into_owned())
            }
            (Self::Network(uri, ..), None) => Some(uri.clone()),
            _ => None,
        }
    }

    pub const fn path_opt(&self) -> Option<&PathBuf> {
        match self {
            Self::Path(path) => Some(path),
            Self::Search(SearchLocation::Path(path), ..) => Some(path),
            Self::Network(_, _, path) => path.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn into_path_opt(self) -> Option<PathBuf> {
        match self {
            Self::Path(path) => Some(path),
            Self::Search(SearchLocation::Path(path), ..) => Some(path),
            Self::Network(_, _, path) => path,
            _ => None,
        }
    }

    pub fn with_path(&self, path: PathBuf) -> Self {
        let path = Self::expand_tilde(path);
        match self {
            Self::Path(..) => Self::Path(path),
            Self::Search(SearchLocation::Path(_), term, show_hidden, time) => Self::Search(
                SearchLocation::Path(path),
                term.clone(),
                *show_hidden,
                *time,
            ),

            other => other.clone(),
        }
    }

    /// This location after its path was edited to read `text`. Folders at its start that read
    /// as before are the same ones, also where the text cannot hold their names.
    pub(crate) fn with_path_text(&self, text: &str) -> Self {
        let path = self
            .path_opt()
            .into_iter()
            // Without the slash at the end, which the text may have lost
            .flat_map(|path| path.components().as_path().ancestors())
            .find_map(|folder| {
                let shown = folder.to_string_lossy();
                let added = text.strip_prefix(&*shown)?;
                (added.is_empty() || added.starts_with('/') || shown.ends_with('/')).then(|| {
                    let mut path = folder.as_os_str().to_owned();
                    path.push(added);
                    PathBuf::from(path)
                })
            })
            .unwrap_or_else(|| PathBuf::from(text));
        self.with_path(path)
    }

    pub fn with_uri(&self, uri: String) -> Self {
        if let Self::Network(_, name, path) = self {
            Self::Network(uri, name.clone(), path.clone())
        } else {
            self.clone()
        }
    }

    pub fn scan(&self, sizes: IconSizes) -> (Option<Box<Item>>, Vec<Item>) {
        let items = match self {
            Self::Path(path) => scan_path(path, sizes),
            Self::Search(..) => {
                // Search is done incrementally
                Vec::new()
            }
            Self::Trash => Trash::scan(sizes),
            Self::Recents => scan_recents(sizes),
            Self::Network(uri, _, _) => scan_network(uri, sizes),
        };
        let parent_item_opt = match self.path_opt() {
            Some(path) => match item_from_path(path, sizes) {
                Ok(item) => Some(Box::new(item)),
                Err(err) => {
                    log::warn!("failed to get item for {}: {}", path.display(), err);
                    None
                }
            },
            None => None,
        };
        (parent_item_opt, items)
    }

    pub fn title(&self) -> String {
        let folder = match self {
            Self::Path(path) | Self::Search(SearchLocation::Path(path), ..) => {
                plain_folder_name(path)
            }
            Self::Network(_, name, _) => name.clone(),
            _ => String::new(),
        };
        self.title_in(&folder)
    }

    /// The title, where `folder` is the name of the folder shown or searched.
    pub(crate) fn title_in(&self, folder: &str) -> String {
        match self {
            Self::Path(_) | Self::Network(..) => folder.to_owned(),
            Self::Search(location, term, ..) => {
                let name = match location {
                    SearchLocation::Path(_) => folder.to_owned(),
                    SearchLocation::Trash => fl!("trash"),
                    SearchLocation::Recents => fl!("recents"),
                };

                //TODO: translate
                format!("Search \"{term}\": {name}")
            }
            Self::Trash => {
                fl!("trash")
            }
            Self::Recents => {
                fl!("recents")
            }
        }
    }

    /// Expand a path that starts with "~" with the
    /// user's home directory
    pub fn expand_tilde(path: PathBuf) -> PathBuf {
        let mut components = path.components();
        match components.next() {
            Some(path::Component::Normal(os_str)) if os_str == "~" => {
                if let Some(home) = dirs::home_dir() {
                    home.join(components.as_path())
                } else {
                    path
                }
            }
            _ => path,
        }
    }

    pub fn is_trash(&self) -> bool {
        matches!(
            self,
            Location::Trash | Location::Search(SearchLocation::Trash, ..)
        )
    }

    pub fn is_recents(&self) -> bool {
        matches!(
            self,
            Location::Recents | Location::Search(SearchLocation::Recents, ..)
        )
    }

    /// Returns true if this location supports paste operations (not Trash)
    pub fn supports_paste(&self) -> bool {
        matches!(
            self,
            Self::Path(..) | Self::Search(..) | Self::Recents | Self::Network(_, _, Some(_))
        )
    }
}

/// The URI of the enclosing folder and the decoded name of the last one, if `uri` is not a root.
fn split_uri(uri: &str) -> Option<(String, OsString)> {
    let (scheme, rest) = uri.split_once("://")?;
    let (parent, name) = rest.trim_end_matches('/').rsplit_once('/')?;
    let name = percent_encoding::percent_decode_str(name).collect();
    Some((format!("{scheme}://{parent}/"), OsString::from_vec(name)))
}

/// The name of the last folder of `uri`, or of its host.
fn uri_name(uri: &str) -> String {
    if let Some((_, name)) = split_uri(uri) {
        return name.to_string_lossy().into_owned();
    }
    let host = uri.split_once("://").map_or(uri, |(_, rest)| rest);
    match host.trim_end_matches('/') {
        "" => fl!("networks"),
        host => host.to_owned(),
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum SearchLocation {
    Path(PathBuf),
    Recents,
    Trash,
}

impl std::fmt::Display for SearchLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => write!(f, "{}", path.display()),
            Self::Recents => write!(f, "recents"),
            Self::Trash => write!(f, "trash"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(uri: &str, name: &str, path: Option<&str>) -> Location {
        Location::Network(uri.into(), name.into(), path.map(PathBuf::from))
    }

    #[test]
    fn a_network_folder_is_enclosed_by_its_uri_up_to_the_mount() {
        let share = "/run/user/1000/gvfs/smb-share:server=nas,share=media";
        let books = network(
            "smb://nas/media/My%20Books/",
            "My Books",
            Some(&format!("{share}/My Books")),
        );
        let root = network("smb://nas/media/", "media", Some(share));
        assert_eq!(books.enclosing(), Some(root.clone()));
        assert_eq!(
            root.enclosing(),
            Some(Location::Path("/run/user/1000/gvfs".into()))
        );

        let server = network("smb://nas/", "nas", None);
        assert_eq!(
            network("smb://nas/media/", "media", None).enclosing(),
            Some(server.clone())
        );
        assert_eq!(server.enclosing(), None);
        assert_eq!(network("network:///", "Networks", None).enclosing(), None);
        assert_eq!(Location::Path("/".into()).enclosing(), None);
        assert_eq!(Location::Trash.enclosing(), None);
    }

    #[test]
    fn an_edited_path_keeps_the_folders_that_read_as_before() {
        let raw = |path: &[u8]| Location::Path(OsString::from_vec(path.to_vec()).into());
        for (before, text, after) in [
            (
                &b"/old/caf\xe9/"[..],
                "/old/caf\u{fffd}/",
                &b"/old/caf\xe9/"[..],
            ),
            (b"/old/caf\xe9/", "/old/caf\u{fffd}", b"/old/caf\xe9"),
            (
                b"/old/caf\xe9/",
                "/old/caf\u{fffd}/new",
                b"/old/caf\xe9/new",
            ),
            (b"/old/caf\xe9/a/b", "/old/caf\u{fffd}/c", b"/old/caf\xe9/c"),
            // Another name, as typed
            (
                b"/old/caf\xe9",
                "/old/caf\u{fffd}s",
                "/old/caf\u{fffd}s".as_bytes(),
            ),
            (b"/old/caf\xe9/", "/old/caf", b"/old/caf"),
            (b"/old/plain/", "relative", b"relative"),
        ] {
            assert_eq!(raw(before).with_path_text(text), raw(after), "{text}");
        }
    }

    #[test]
    fn the_text_of_a_folder_is_its_path_or_else_its_uri() {
        let text = |location: Location| location.path_text();
        assert_eq!(
            text(Location::Path("/tmp/a b/".into())).as_deref(),
            Some("/tmp/a b")
        );
        assert_eq!(text(Location::Path("/".into())).as_deref(), Some("/"));
        assert_eq!(
            text(network("sftp://nas/a/", "a", Some("/gvfs/nas/a"))).as_deref(),
            Some("/gvfs/nas/a")
        );
        assert_eq!(
            text(network("smb://nas/", "nas", None)).as_deref(),
            Some("smb://nas/")
        );
        assert_eq!(text(Location::Recents), None);
    }
}
