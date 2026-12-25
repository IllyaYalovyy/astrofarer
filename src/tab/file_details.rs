//! What the previewed file says about itself, read in the background while it is shown.

use cosmic::iced::Subscription;
use cosmic::iced::futures;
use mime_guess::Mime;
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{Message, Tab};
use crate::app::{PreviewItem, PreviewKind};
use crate::file_details::FileDetails;
use crate::item::Item;
use crate::{mime_app, operation};

/// How long a file must stay selected before it is read, so that moving through a folder with
/// the arrow keys reads only the file where it ends.
const SETTLE_TIME: Duration = Duration::from_millis(150);
/// Files whose details are kept.
const MAX_KEPT: usize = 256;

/// Tells whether a file changed since it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileVersion {
    modified: Option<SystemTime>,
    bytes: Option<u64>,
}

impl FileVersion {
    fn of(item: &Item) -> Self {
        Self {
            modified: item.metadata.modified(),
            bytes: item.metadata.file_size(),
        }
    }
}

pub(super) type KeptDetails = FxHashMap<PathBuf, (FileVersion, FileDetails)>;

#[derive(Clone)]
struct Request {
    path: PathBuf,
    version: FileVersion,
    mime: Mime,
}

impl Hash for Request {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.path.hash(state);
        self.version.hash(state);
    }
}

async fn read(request: Request) -> Message {
    let Request {
        path,
        version,
        mime,
    } = request;
    tokio::time::sleep(SETTLE_TIME).await;
    while operation::is_actively_writing_to(&path) {
        operation::actively_writing_tick().await;
    }
    let source = path.clone();
    let details = tokio::task::spawn_blocking(move || FileDetails::read(&source, &mime))
        .await
        .unwrap_or_else(|err| {
            log::warn!("failed to read details of {}: {err}", path.display());
            FileDetails::default()
        });
    Message::FileDetails(path, version, details)
}

impl Tab {
    /// The one item that a preview of `kind` shows; `None` if it shows several or nothing.
    pub(crate) fn previewed_item<'a>(&'a self, kind: &'a PreviewKind) -> Option<&'a Item> {
        match kind {
            PreviewKind::Custom(PreviewItem(item)) => Some(item),
            PreviewKind::Location(location) => self
                .items_opt()?
                .iter()
                .find(|item| item.location_opt.as_ref() == Some(location)),
            PreviewKind::Selected => {
                let mut selected = self.items_opt()?.iter().filter(|item| item.state.selected);
                match (selected.next(), selected.next()) {
                    (Some(item), None) => Some(item),
                    (Some(_), Some(_)) => None,
                    (None, _) => self.parent_item_opt.as_deref(),
                }
            }
        }
    }

    /// The content of a preview of `kind`; `None` if there is nothing to show.
    pub(crate) fn preview<'a>(
        &'a self,
        kind: &'a PreviewKind,
        mime_apps: Option<&'a mime_app::MimeAppCache>,
        military_time: bool,
    ) -> Option<cosmic::Element<'a, Message>> {
        if let Some(item) = self.previewed_item(kind) {
            return Some(item.preview_view(
                mime_apps,
                military_time,
                self.dir_size(item),
                item.path_opt().and_then(|path| self.file_details(path)),
            ));
        }
        let several = matches!(kind, PreviewKind::Selected)
            && self
                .items_opt()
                .is_some_and(|items| items.iter().any(|item| item.state.selected));
        several.then(|| self.multi_preview_view(mime_apps))
    }

    /// What was read of the file at `path`. After a change this is what it said before, until
    /// it has been read again.
    pub(crate) fn file_details(&self, path: &Path) -> Option<&FileDetails> {
        self.file_details.get(path).map(|(_, details)| details)
    }

    pub(super) fn keep_file_details(
        &mut self,
        path: PathBuf,
        version: FileVersion,
        details: FileDetails,
    ) {
        if self.file_details.len() >= MAX_KEPT {
            self.file_details.clear();
        }
        self.file_details.insert(path, (version, details));
    }

    /// Reads the file that a preview of `kind` shows, unless that was done. Must only run while
    /// the preview is visible.
    pub(crate) fn file_details_subscription(
        &self,
        kind: &PreviewKind,
    ) -> Option<Subscription<Message>> {
        let item = self.previewed_item(kind)?;
        let path = item.path_opt()?;
        if item.metadata.is_dir() || !FileDetails::supports(&item.mime) {
            return None;
        }
        let version = FileVersion::of(item);
        if self
            .file_details
            .get(path)
            .is_some_and(|(read, _)| *read == version)
        {
            return None;
        }
        let request = Request {
            path: path.clone(),
            version,
            mime: item.mime.clone(),
        };
        Some(Subscription::run_with(request, |request| {
            futures::stream::once(read(request.clone()))
        }))
    }
}
