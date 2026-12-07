//! The status bar below the file list.
//!
//! It is drawn from what the tab already holds. A folder adds only a size that some
//! other feature has counted: nothing here reads the disk or starts a walk. The
//! available space is queried by the application, which hands it to
//! [`Tab::set_available_space`].

use std::path::{Path, PathBuf};

use cosmic::iced::advanced::text;
use cosmic::iced::{Alignment, Length};
use cosmic::{Element, theme, widget};

use super::{Message, Tab};
use crate::folder_size::SizeCell;
use crate::item::{DirSize, Item, ItemMetadata};
use crate::{fl, format_size};

/// Fixed so that the items can be laid out in what is left of the view.
pub(super) const STATUS_BAR_HEIGHT: f32 = 24.0;

/// Bytes available to the user on the filesystem holding `path`, if it says.
/// This can block, notably on network filesystems.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // The field types differ between targets
pub(crate) fn available_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a C string and `stat` has room for the result
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs succeeded, so it filled `stat`
    let stat = unsafe { stat.assume_init() };
    // Some virtual and remote filesystems report no blocks instead of failing
    (stat.f_blocks != 0).then(|| (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[cfg(not(unix))]
pub(crate) fn available_space(_path: &Path) -> Option<u64> {
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bytes {
    Exact(u64),
    /// Some of the sizes are not, or not completely, known.
    AtLeast(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Summary {
    /// Listed items, including those in collapsed sections.
    pub items: usize,
    pub selected: usize,
    /// Of the selected items, or of the listed ones when none is selected. `None`
    /// if there are no items or nothing is known about their size.
    pub bytes: Option<Bytes>,
}

impl Summary {
    pub fn label(&self) -> String {
        let mut label = fl!("status-items", items = self.items);
        if self.selected > 0 {
            label.push_str(" · ");
            label.push_str(&fl!("status-selected", selected = self.selected));
        }
        let size = self.bytes.map(|bytes| match bytes {
            Bytes::Exact(bytes) => format_size(bytes),
            Bytes::AtLeast(bytes) => fl!("folder-size-partial", size = format_size(bytes)),
        });
        if let Some(size) = size {
            label.push_str(&format!(" ({size})"));
        }
        label
    }
}

#[derive(Default)]
struct Total {
    items: usize,
    bytes: u64,
    incomplete: bool,
}

impl Total {
    fn add(&mut self, (bytes, exact): (u64, bool)) {
        self.items += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        self.incomplete |= !exact;
    }

    fn bytes(&self) -> Option<Bytes> {
        match (self.items, self.incomplete, self.bytes) {
            (0, ..) | (_, true, 0) => None,
            (_, false, bytes) => Some(Bytes::Exact(bytes)),
            (_, true, bytes) => Some(Bytes::AtLeast(bytes)),
        }
    }
}

impl Tab {
    /// Bytes of `item` known so far, and whether that is all of it.
    fn known_size(&self, item: &Item, folder_sizes: bool) -> (u64, bool) {
        if !item.metadata.is_dir() {
            let size = match item.metadata {
                ItemMetadata::SimpleFile { size } => Some(size),
                _ => item.metadata.file_size(),
            };
            return size.map_or((0, false), |size| (size, true));
        }
        // Counted for the Size column, or else for the details pane
        match folder_sizes.then(|| self.folder_size_cell(item)).flatten() {
            Some(SizeCell::Counted(bytes)) => return (bytes, true),
            Some(SizeCell::Counting(bytes) | SizeCell::Partial(bytes)) => return (bytes, false),
            Some(SizeCell::Waiting | SizeCell::Unknown | SizeCell::Stopped) | None => {}
        }
        match self.dir_size(item) {
            Some(DirSize::Directory { counted, partial }) => (counted.bytes, !partial),
            Some(DirSize::Calculating(_, progress)) => (progress.bytes, false),
            Some(DirSize::Error(_)) | None => (0, false),
        }
    }

    /// `None` while the location is loading.
    pub(super) fn status_summary(&self) -> Option<Summary> {
        let items = self.items_opt.as_ref()?;
        let folder_sizes = self.folder_sizes_offered();
        let mut listed = Total::default();
        let mut selected = Total::default();
        for item in items {
            let shown = self.config.show_hidden || !item.hidden;
            // File actions also apply to a selected item that has since been hidden
            if !shown && !item.state.selected {
                continue;
            }
            let size = self.known_size(item, folder_sizes);
            if shown {
                listed.add(size);
            }
            if item.state.selected {
                selected.add(size);
            }
        }
        let scope = if selected.items > 0 {
            &selected
        } else {
            &listed
        };
        Some(Summary {
            items: listed.items,
            selected: selected.items,
            bytes: scope.bytes(),
        })
    }

    /// Takes the answer for `path`, ignoring one for a location since left.
    pub(crate) fn set_available_space(&mut self, path: PathBuf, space: Option<u64>) {
        if self.location.path_opt() == Some(&path) {
            self.available_space = space.map(|space| (path, space));
        }
    }

    /// Available space of the current location, if known.
    pub(super) fn available_space(&self) -> Option<u64> {
        self.available_space
            .as_ref()
            .filter(|(path, _)| self.location.path_opt() == Some(path))
            .map(|&(_, space)| space)
    }

    pub(super) fn status_bar(&self) -> Element<'_, Message> {
        let spacing = theme::spacing();

        let line = |label: String| {
            widget::text::caption(label)
                .wrapping(text::Wrapping::None)
                .ellipsize(text::Ellipsize::End(text::EllipsizeHeightLimit::Lines(1)))
        };
        let summary = self
            .status_summary()
            .map(|summary| summary.label())
            .unwrap_or_default();
        let mut row = widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .push(line(summary).width(Length::Fill));
        if let Some(space) = self.available_space() {
            row = row.push(line(fl!("status-available", size = format_size(space))));
        }

        widget::container(row)
            .padding([0, spacing.space_s])
            .width(Length::Fill)
            .height(Length::Fixed(STATUS_BAR_HEIGHT))
            .align_y(Alignment::Center)
            .into()
    }
}
