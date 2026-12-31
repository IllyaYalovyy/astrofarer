//! The selected items, for actions that treat a folder and a file differently.

use rustc_hash::FxHashSet;
use std::path::PathBuf;

use super::Tab;
use crate::ask::{self, PathKind};
use crate::item::ItemMetadata;

/// The selected items that have a path, and which of them are folders.
#[derive(Clone, Debug, Default)]
pub struct Chosen {
    pub(crate) paths: Vec<PathBuf>,
    folders: FxHashSet<PathBuf>,
    /// Links that a search found. It lists the link itself, so only the drive can tell whether
    /// one leads to a folder.
    links: Vec<PathBuf>,
}

impl Chosen {
    /// The folders in the order shown.
    pub(crate) fn folders(&self) -> impl Iterator<Item = &PathBuf> {
        self.paths.iter().filter(|path| self.is_folder(path))
    }

    pub(crate) fn is_folder(&self, path: &PathBuf) -> bool {
        self.folders.contains(path)
    }

    /// Asks the drive.
    fn follow_links(mut self) -> Self {
        let links = std::mem::take(&mut self.links).into_iter();
        self.folders
            .extend(links.filter(|link| PathKind::of(link).is_folder()));
        self
    }

    /// This if it is known which items are folders, or else the question that passes it on as
    /// a message once that is known.
    pub(crate) fn known_or_ask<M: Send + 'static>(
        self,
        message: impl Fn(Self) -> M + Send + 'static,
    ) -> Result<Self, cosmic::Task<M>> {
        if self.links.is_empty() {
            return Ok(self);
        }
        Err(ask::ask(move || self.follow_links(), message))
    }
}

impl Tab {
    pub(crate) fn chosen(&self) -> Chosen {
        let mut chosen = Chosen::default();
        for item in self.selected_items() {
            let Some(path) = item.path_opt() else {
                continue;
            };
            chosen.paths.push(path.clone());
            if item.metadata.is_dir() {
                chosen.folders.insert(path.clone());
            } else if let ItemMetadata::Path { metadata, .. } = &item.metadata
                && metadata.is_symlink()
            {
                chosen.links.push(path.clone());
            }
        }
        chosen
    }
}
