//! What Details show of a file that its listing does not tell. It is asked in the background while
//! the file is previewed.

use cosmic::iced::Subscription;
use cosmic::iced::futures::{self, StreamExt};
use rustc_hash::FxHashMap;
use std::fs::Metadata;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::{Message, Tab, user_name};
use crate::app::PreviewKind;
use crate::ask;
use crate::item::Item;

#[derive(Clone, Debug)]
pub struct Properties {
    metadata: Metadata,
    /// The names of the owner and the group, empty for those without one
    pub(crate) owner: String,
    pub(crate) group: String,
}

impl Properties {
    /// The metadata of `item`: as listed, or else as it was asked for Details.
    pub(crate) fn metadata_of(item: &Item, properties: Option<&Self>) -> Option<Metadata> {
        item.file_metadata()
            .or_else(|| properties.map(|properties| properties.metadata.clone()))
    }
}

/// What is known of the files that were previewed, and of which listing.
pub(super) type KeptProperties = FxHashMap<PathBuf, (u64, Properties)>;

struct Request {
    listing: u64,
    /// Each with its metadata if that was listed
    files: Vec<(PathBuf, Option<Metadata>)>,
}

impl Hash for Request {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.listing.hash(state);
        for (path, _) in &self.files {
            path.hash(state);
        }
    }
}

fn group_name(gid: u32) -> Option<String> {
    uzers::get_group_by_gid(gid).and_then(|group| group.name().to_str().map(str::to_owned))
}

fn read(files: Vec<(PathBuf, Option<Metadata>)>) -> Vec<(PathBuf, Properties)> {
    let mut owners = FxHashMap::default();
    let mut groups = FxHashMap::default();
    files
        .into_iter()
        .filter_map(|(path, listed)| {
            let metadata = listed.or_else(|| std::fs::metadata(&path).ok())?;
            let owner = owners
                .entry(metadata.uid())
                .or_insert_with_key(|uid| user_name(*uid).unwrap_or_default())
                .clone();
            let group = groups
                .entry(metadata.gid())
                .or_insert_with_key(|gid| group_name(*gid).unwrap_or_default())
                .clone();
            Some((
                path,
                Properties {
                    metadata,
                    owner,
                    group,
                },
            ))
        })
        .collect()
}

impl Tab {
    /// What was last asked of `item`.
    pub(crate) fn properties(&self, item: &Item) -> Option<&Properties> {
        let (_, properties) = self.properties.get(item.path_opt()?)?;
        Some(properties)
    }

    /// Has the files that are previewed asked again, as something changed.
    pub(crate) fn outdate_properties(&mut self) {
        self.listing += 1;
    }

    pub(super) fn keep_properties(&mut self, listing: u64, files: Vec<(PathBuf, Properties)>) {
        self.properties.extend(
            files
                .into_iter()
                .map(|(path, properties)| (path, (listing, properties))),
        );
    }

    /// Asks about the files that a preview of `kind` shows, unless that was done since they were
    /// listed or changed.
    fn properties_subscription(&self, kind: &PreviewKind) -> Option<Subscription<Message>> {
        let mut shown: Vec<&Item> = self.previewed_item(kind).into_iter().collect();
        if shown.is_empty() && matches!(kind, PreviewKind::Selected) {
            shown.extend(self.selected_items());
        }
        let files: Vec<_> = shown
            .into_iter()
            .filter_map(|item| Some((item.path_opt()?, item)))
            .filter(|(path, _)| {
                self.properties
                    .get(*path)
                    .is_none_or(|(listing, _)| *listing != self.listing)
            })
            .map(|(path, item)| (path.clone(), item.file_metadata()))
            .collect();
        if files.is_empty() {
            return None;
        }
        let request = Request {
            listing: self.listing,
            files,
        };
        Some(Subscription::run_with(request, |request| {
            let (listing, files) = (request.listing, request.files.clone());
            // Without an end, so that files that say nothing are not asked over and over
            futures::stream::once(ask::away(move || read(files)))
                .filter_map(futures::future::ready)
                .map(move |files| Message::Properties(listing, files))
                .chain(futures::stream::pending())
        }))
    }

    /// Asks what a preview of `kind` shows besides the listing. Must only run while the preview
    /// is visible.
    pub(crate) fn preview_subscription(&self, kind: &PreviewKind) -> Subscription<Message> {
        Subscription::batch(
            self.file_details_subscription(kind)
                .into_iter()
                .chain(self.properties_subscription(kind)),
        )
    }
}
