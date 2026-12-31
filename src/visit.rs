//! Going to a folder. Its drive is asked in the background, and the tab stays where it is until
//! the drive has answered, so that a share that is silent does not hold the window.

use rustc_hash::FxHashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::ask::PathKind;
use crate::item::folder_name;
use crate::location::{EditLocation, Location};
use crate::type_filter::TypeFilter;

/// The names of the folders on the way to a location, as their drive displays them.
pub(crate) type FolderNames = FxHashMap<PathBuf, String>;

/// Where a tab is asked to go.
#[derive(Clone, Debug)]
pub enum Target {
    Location(Location),
    /// What was entered in the path field
    Typed(EditLocation),
}

/// What to do with the answer.
#[derive(Clone, Debug)]
pub enum Purpose {
    /// Show the folder, or that of a file with the file selected. In the history of the tab this
    /// is a new entry, or else the one given.
    Go { history_i: Option<usize> },
    /// Show a folder, open a file.
    Open,
    /// Show a folder. The window deals with a sidebar entry that leads to none.
    Sidebar,
    /// Show the folder a new tab was opened at, with these files selected.
    NewTab {
        select: Option<Vec<PathBuf>>,
        /// Shown if there is nothing at the location
        fallback: Option<Location>,
    },
    /// Show the folder of these files with them selected. A dialog that asks for a file uses the
    /// first one, unless it is a folder.
    ShowFiles {
        files: Vec<PathBuf>,
        /// See [`crate::tab::Tab::change_location_with_history`]
        compact_history: bool,
    },
}

/// Where a tab is, and what Back and Forward lead to from there.
#[derive(Clone, Debug)]
pub(crate) struct Trail {
    pub(crate) at: Location,
    pub(crate) history: Vec<Location>,
    pub(crate) history_i: usize,
}

impl Trail {
    /// The entry of the history that Back leads to.
    pub(crate) fn back(&self) -> Option<usize> {
        let history_i = self.history_i.checked_sub(1)?;
        (history_i < self.history.len()).then_some(history_i)
    }

    /// The entry of the history that Forward leads to.
    pub(crate) fn forward(&self) -> Option<usize> {
        let history_i = self.history_i.checked_add(1)?;
        (history_i < self.history.len()).then_some(history_i)
    }

    /// The folder that "Up" opens. Search results have none.
    pub(crate) fn up(&self) -> Option<Location> {
        match self.at {
            Location::Path(_) | Location::Network(..) => self.at.enclosing(),
            _ => None,
        }
    }
}

/// Makes `location` the newest entry of `history`, after the one at `history_i`. With `compact`
/// it takes the place of an entry for the same folder.
pub(crate) fn enter_in_history(
    history: &mut Vec<Location>,
    history_i: &mut usize,
    location: &Location,
    compact: bool,
) {
    history.truncate(*history_i + 1);
    let same_folder = match (history.last(), location) {
        (Some(Location::Network(last, ..)), Location::Network(uri, ..)) => last == uri,
        (Some(last), _) => last.path_opt().is_some() && last.path_opt() == location.path_opt(),
        (None, _) => false,
    };
    if compact && same_folder {
        history.pop();
    }
    *history_i = history.len();
    history.push(location.clone());
}

/// A tab on its way to a location.
#[derive(Clone, Debug)]
pub struct Visit {
    /// Tells it from later ones of the same tab, which take its place
    pub(crate) id: u64,
    pub(crate) from: Trail,
    pub(crate) target: Target,
    pub(crate) purpose: Purpose,
    /// The types a file dialog was asked for
    pub(crate) filter: Option<Arc<TypeFilter>>,
}

impl Visit {
    /// Where the tab will be if the drive answers that the target is a folder.
    pub(crate) fn heading(&self) -> Trail {
        let mut trail = self.from.clone();
        let target = match &self.target {
            Target::Location(location) => Some(location.clone()),
            Target::Typed(typed) => typed.clone().resolve(),
        };
        let Some(target) = target else {
            return trail;
        };
        let compact = match self.purpose {
            Purpose::Go {
                history_i: Some(history_i),
            } => {
                trail.at = target;
                trail.history_i = history_i;
                return trail;
            }
            Purpose::NewTab { .. } => {
                trail.history.clear();
                true
            }
            Purpose::ShowFiles {
                compact_history, ..
            } => compact_history,
            _ => true,
        };
        let Trail {
            history, history_i, ..
        } = &mut trail;
        enter_in_history(history, history_i, &target, compact);
        trail.at = target;
        trail
    }

    /// Asks the drive.
    pub(crate) fn look_up(self) -> Arrival {
        let asked = match self.target {
            Target::Location(location) => Some(location),
            Target::Typed(typed) => typed.submit(),
        };
        let mut place = asked.map(Place::look_up);
        if let Purpose::NewTab {
            fallback: Some(fallback),
            ..
        } = &self.purpose
            && place
                .as_ref()
                .is_some_and(|place| place.kind == PathKind::Missing)
        {
            place = Some(Place::look_up(fallback.clone()));
        }
        let pick = match &self.purpose {
            Purpose::ShowFiles { files, .. } => files
                .first()
                .is_some_and(|file| !PathKind::of(file).is_folder()),
            _ => false,
        };
        let admitted = match (&self.purpose, &self.filter, &place) {
            (Purpose::Sidebar, Some(filter), Some(place)) if place.kind == PathKind::File => {
                let path = place.asked.path_opt();
                path.is_some_and(|path| filter.admits_file(path))
            }
            _ => true,
        };
        Arrival {
            id: self.id,
            purpose: self.purpose,
            place: place.map(Box::new),
            pick,
            admitted,
        }
    }
}

/// The answer to a [`Visit`].
#[derive(Clone, Debug)]
pub struct Arrival {
    pub(crate) id: u64,
    pub(crate) purpose: Purpose,
    /// `None` if what was typed leads nowhere
    pub(crate) place: Option<Box<Place>>,
    /// The first of the files to show is no folder
    pub(crate) pick: bool,
    /// A sidebar entry is not a file of another type than the file dialog was asked for
    pub(crate) admitted: bool,
}

/// What a drive says about a location.
#[derive(Clone, Debug)]
pub struct Place {
    pub(crate) asked: Location,
    pub(crate) kind: PathKind,
    /// The normalized folder: the location itself, or for a file or a missing one that holding it.
    pub(crate) folder: Option<Location>,
    /// The normalized path of what is no folder
    pub(crate) file: Option<PathBuf>,
    pub(crate) names: FolderNames,
}

impl Place {
    /// Asks the drive.
    pub(crate) fn look_up(asked: Location) -> Self {
        let kind = asked
            .path_opt()
            .map_or(PathKind::Folder, |path| PathKind::of(path));
        let location = asked.normalize();
        let (folder, file) = if kind.is_folder() {
            (Some(location), None)
        } else {
            let file = location.path_opt().cloned();
            let holding = file
                .as_deref()
                .and_then(|path| path.parent())
                .map(|parent| location.with_path(parent.to_path_buf()))
                .filter(|holding| holding.path_opt().is_some_and(|path| path.is_dir()))
                .map(|holding| holding.normalize());
            (holding, file)
        };
        let names = folder
            .as_ref()
            .and_then(Location::path_opt)
            .into_iter()
            .flat_map(|path| path.ancestors())
            .map(|path| (path.to_path_buf(), folder_name(path)))
            .collect();
        Self {
            asked,
            kind,
            folder,
            file,
            names,
        }
    }
}
