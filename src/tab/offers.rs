//! What the context menu offers for the selected files because of their contents. They are read
//! in the background when the menu is asked for.

use mime_guess::Mime;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

use super::{Message, Tab};
use crate::archive;
use crate::ask;
use crate::item::{FsKind, Item, ItemMetadata};
use crate::location::Location;

/// What a launcher says about itself, if launchers are read at all.
#[cfg(feature = "desktop")]
type LauncherEntry = cosmic::desktop::DesktopEntryData;
#[cfg(not(feature = "desktop"))]
type LauncherEntry = ();

/// The offers for a selection. None of them stand until the files have been read.
#[derive(Clone, Debug, Default)]
pub struct Offers {
    /// The selection they are for
    selected: Vec<Option<Location>>,
    /// Every file is an archive that can be extracted.
    pub(crate) extract: bool,
    /// Archives that cannot be tested are reported as incomplete next to those that can.
    pub(crate) verify: bool,
    /// The single trusted launcher that is selected. The names and commands of an untrusted
    /// one's actions come from the file, so they are not offered.
    pub(crate) launcher: Option<LauncherEntry>,
}

/// A selected item, with its path and metadata if it may be read. A remote file is not, as that
/// could take long.
type Candidate = (Mime, Option<(PathBuf, Metadata)>);

fn candidate(item: &Item) -> Candidate {
    let file = match &item.metadata {
        ItemMetadata::Path { metadata, .. } if FsKind::new(metadata) == FsKind::Local => {
            item.path_opt().map(|path| (path.clone(), metadata.clone()))
        }
        _ => None,
    };
    (item.mime.clone(), file)
}

fn trusted_launcher(selected: &[Option<Location>]) -> Option<LauncherEntry> {
    let [Some(Location::Path(path))] = selected else {
        return None;
    };
    (path.extension()? == "desktop").then_some(())?;
    #[cfg(feature = "desktop")]
    return read_launcher(path);
    #[cfg(not(feature = "desktop"))]
    Some(())
}

#[cfg(feature = "desktop")]
fn read_launcher(path: &Path) -> Option<LauncherEntry> {
    if !crate::launcher::is_trusted(path) {
        return None;
    }
    use i18n_embed::LanguageLoader;

    let language = crate::localize::LANGUAGE_LOADER.current_language().language;
    cosmic::desktop::load_desktop_file(&[language.as_str().into()], path.to_owned())
}

impl Offers {
    /// Reads the files.
    fn read(selected: Vec<Option<Location>>, candidates: &[Candidate]) -> Self {
        let offered = |offer: fn(&Mime, Option<(&Path, &Metadata)>) -> bool| {
            candidates.iter().map(move |(mime, file)| {
                let file = file.as_ref();
                offer(
                    mime,
                    file.map(|(path, metadata)| (path.as_path(), metadata)),
                )
            })
        };
        let extract = offered(archive::can_extract).all(|yes| yes);
        Self {
            extract,
            verify: extract && offered(archive::can_verify).any(|yes| yes),
            launcher: trusted_launcher(&selected),
            selected,
        }
    }
}

impl Tab {
    pub(super) fn selected_items(&self) -> impl Iterator<Item = &Item> {
        let items = self.items_opt().into_iter().flatten();
        items.filter(|item| item.state.selected)
    }

    /// The offers for the present selection, once they are known.
    pub(crate) fn offers(&self) -> Option<&Offers> {
        let selected = self.selected_items().map(|item| &item.location_opt);
        selected
            .eq(self.offers.selected.iter())
            .then_some(&self.offers)
    }

    /// Reads what to offer for the present selection, without a task.
    #[cfg(test)]
    pub(crate) fn read_offers(&mut self) {
        let (selected, candidates): (Vec<_>, Vec<_>) = self
            .selected_items()
            .map(|item| (item.location_opt.clone(), candidate(item)))
            .unzip();
        self.offers = Offers::read(selected, &candidates);
    }

    /// Reads what to offer for the present selection.
    pub(super) fn look_up_offers(&self) -> Option<cosmic::Task<Message>> {
        let (selected, candidates): (Vec<_>, Vec<_>) = self
            .selected_items()
            .map(|item| (item.location_opt.clone(), candidate(item)))
            .unzip();
        (!selected.is_empty()).then(|| {
            let read = move || Box::new(Offers::read(selected, &candidates));
            ask::ask(read, Message::Offers)
        })
    }
}
