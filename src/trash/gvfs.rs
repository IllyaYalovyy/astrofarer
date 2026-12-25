use gio::prelude::*;
use mime_guess::mime;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::IconSizes;
use crate::err_str;
use crate::item::{Item, ItemMetadata, ItemState, ItemThumbnail, SearchItem, folder_icon};
use crate::location::Location;
use crate::mime_icon::{mime_for_path, mime_icon};
use crate::scan::{EntryFacts, SearchQuery};
use crate::trash::{Trash, TrashExt, TrashItemSize, trash_files_dir};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TrashItem {
    file: gio::File,
    pub name: OsString,
    pub original_path: PathBuf,
    size: TrashItemSize,
    pub time_deleted: Option<SystemTime>,
}

const SCAN_ATTRIBUTES: &str = "standard::name,\
standard::display-name,\
standard::type,\
standard::size,\
standard::icon,\
standard::is-hidden,\
time::modified,\
trash::orig-path,\
trash::deletion-date";

#[cfg(test)]
thread_local! {
    pub(crate) static FORBID_TRASH_COUNT_QUERY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For a path inside a trash `files/` directory, reconstruct the original path
/// by reading the parent `.trashinfo` file.
///
/// Given `~/.local/share/Trash/files/folder/sub/file.txt`:
/// - The top-level trashed item is `folder`
/// - Read `~/.local/share/Trash/info/folder.trashinfo` to get the original path
/// - Compute: `<original_path>/sub/file.txt`
pub fn original_path_for_trash_child(p: &Path) -> Option<PathBuf> {
    let files = trash_files_dir(p)?;
    let root = files.parent()?;
    let top = p.strip_prefix(files).ok()?.components().next()?;
    let mut trashinfo_name = top.as_os_str().to_os_string();
    trashinfo_name.push(".trashinfo");
    let info = std::fs::read_to_string(root.join("info").join(trashinfo_name)).ok()?;
    let encoded = info.lines().find_map(|l| l.strip_prefix("Path="))?.trim();
    let orig: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
    let rel = p.strip_prefix(files.join(top)).ok()?;
    let mut result = PathBuf::from(OsString::from_vec(orig));
    if !rel.as_os_str().is_empty() {
        result.push(rel);
    }
    Some(result)
}

pub fn trash_file() -> gio::File {
    gio::File::for_uri("trash:///")
}

pub fn item_from_trash_entry(entry: TrashItem, size: TrashItemSize, sizes: IconSizes) -> Item {
    let name = entry.name.to_string_lossy().to_string();
    let display_name = Item::display_name(&name);

    let mut location_opt = entry.file.path().map(Location::Path);
    if location_opt.is_none() {
        match entry.file.query_info(
            gio::FILE_ATTRIBUTE_STANDARD_TARGET_URI,
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        ) {
            Ok(info) => {
                if let Some(target_uri) =
                    info.attribute_as_string(gio::FILE_ATTRIBUTE_STANDARD_TARGET_URI)
                {
                    location_opt = gio::File::for_uri(&target_uri).path().map(Location::Path);
                }
            }
            Err(err) => {
                log::error!("failed to query info for trash item {}: {}", name, err);
            }
        };
    }

    let (mime, icon_handle_grid, icon_handle_list, icon_handle_list_condensed) = match size {
        TrashItemSize::Entries(_) => (
            "inode/directory".parse().unwrap(),
            folder_icon(&entry.original_path, sizes.grid()),
            folder_icon(&entry.original_path, sizes.list()),
            folder_icon(&entry.original_path, sizes.list_condensed()),
        ),
        TrashItemSize::Bytes(_) => {
            // This passes remote = true so it does not read from the original path
            let mime = mime_for_path(&entry.original_path, None, true);
            (
                mime.clone(),
                mime_icon(mime.clone(), sizes.grid()),
                mime_icon(mime.clone(), sizes.list()),
                mime_icon(mime, sizes.list_condensed()),
            )
        }
    };

    let path_opt = location_opt.as_ref().and_then(Location::path_opt);
    let can_thumbnail = path_opt.is_some()
        && matches!(size, TrashItemSize::Bytes(_))
        && matches!(mime.type_(), mime::IMAGE | mime::VIDEO);
    let image_dimensions = (mime.type_() == mime::IMAGE)
        .then(|| path_opt.and_then(|path| image::image_dimensions(path).ok()))
        .flatten();

    Item {
        name,
        display_name,
        is_mount_point: false,
        is_symlink: path_opt.is_some_and(|path| path.is_symlink()),
        metadata: ItemMetadata::Trash { size, entry },
        hidden: false,
        location_opt,
        image_dimensions,
        mime,
        icon_handle_grid,
        icon_handle_list,
        icon_handle_list_condensed,
        thumbnail_opt: (!can_thumbnail).then_some(ItemThumbnail::NotImage),
        countable: false,
        matching_line: None,
        state: ItemState::default(),
    }
}

pub fn item_from_trash_child(
    path: PathBuf,
    name: String,
    metadata: fs::Metadata,
    sizes: IconSizes,
) -> Option<Item> {
    let Some(original_path) = original_path_for_trash_child(&path) else {
        log::warn!(
            "failed to resolve original path for trash item {}, skipping entry",
            path.display()
        );
        return None;
    };
    let size = if metadata.is_dir() {
        TrashItemSize::Entries(match fs::read_dir(&path) {
            Ok(read_dir) => read_dir.count(),
            Err(err) => {
                log::warn!("failed to read dir {}: {}", path.display(), err);
                0
            }
        })
    } else {
        TrashItemSize::Bytes(metadata.len())
    };
    let entry = TrashItem {
        file: gio::File::for_path(path),
        name: std::ffi::OsString::from(&name),
        original_path,
        size,
        time_deleted: None,
    };
    Some(item_from_trash_entry(entry, size, sizes))
}

impl TrashExt for Trash {
    fn try_entries() -> Result<usize, String> {
        #[cfg(test)]
        assert!(
            !FORBID_TRASH_COUNT_QUERY.get(),
            "unexpected trash:/// item count query"
        );
        let attribute = gio::FILE_ATTRIBUTE_TRASH_ITEM_COUNT;
        let info = trash_file()
            .query_info(
                attribute,
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            )
            .map_err(err_str)?;
        if !info.has_attribute(attribute) {
            return Err("trash item count is unavailable".into());
        }
        info.attribute_uint32(attribute).try_into().map_err(err_str)
    }

    fn list() -> Result<Vec<TrashItem>, String> {
        let file = trash_file();
        let mut infos = file
            .enumerate_children(
                SCAN_ATTRIBUTES,
                gio::FileQueryInfoFlags::NONE,
                gio::Cancellable::NONE,
            )
            .map_err(err_str)?;

        let mut items = Vec::new();
        while let Some(info_res) = infos.next() {
            let info = match info_res {
                Ok(ok) => ok,
                Err(err) => {
                    log::error!("failed to enumerate trash item: {}", err);
                    continue;
                }
            };

            let Some(original_path) = info
                .attribute_as_string(gio::FILE_ATTRIBUTE_TRASH_ORIG_PATH)
                .map(PathBuf::from)
            else {
                log::error!(
                    "trash item {} does not have {} attribute",
                    info.name().display(),
                    gio::FILE_ATTRIBUTE_TRASH_ORIG_PATH
                );
                continue;
            };
            let Some(name) = original_path.file_name().map(|x| x.to_os_string()) else {
                log::error!("original path {} has no filename", original_path.display());
                continue;
            };

            let mut time_deleted = None;
            match info.attribute_as_string(gio::FILE_ATTRIBUTE_TRASH_DELETION_DATE) {
                Some(deletion_date) => {
                    match jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", &deletion_date) {
                        Ok(dt) => {
                            match dt.to_zoned(jiff::tz::TimeZone::system()).and_then(|zoned| {
                                (zoned - jiff::Zoned::UNIX_EPOCH).total(jiff::Unit::Second)
                            }) {
                                Ok(ok) => {
                                    time_deleted =
                                        Some(SystemTime::UNIX_EPOCH + Duration::from_secs_f64(ok));
                                }
                                Err(err) => {
                                    log::error!(
                                        "failed to convert deletion date {}: {}",
                                        deletion_date,
                                        err
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            log::error!("failed to parse deletion date {}: {}", deletion_date, err);
                        }
                    }
                }
                None => {
                    log::error!(
                        "trash item {} does not have {} attribute",
                        info.name().display(),
                        gio::FILE_ATTRIBUTE_TRASH_DELETION_DATE
                    );
                }
            }

            let size = if matches!(info.file_type(), gio::FileType::Directory) {
                let entries = match file.enumerate_children(
                    "standard::name",
                    gio::FileQueryInfoFlags::NONE,
                    gio::Cancellable::NONE,
                ) {
                    Ok(child_infos) => child_infos.count(),
                    Err(err) => {
                        log::error!(
                            "failed to enumerate trash directory {}: {}",
                            name.display(),
                            err
                        );
                        0
                    }
                };
                TrashItemSize::Entries(entries)
            } else {
                TrashItemSize::Bytes(info.size() as u64)
            };

            items.push(TrashItem {
                file: infos.child(&info),
                name,
                original_path,
                size,
                time_deleted,
            });
        }

        Ok(items)
    }

    fn purge(item: TrashItem) -> Result<(), String> {
        item.file.delete(gio::Cancellable::NONE).map_err(err_str)
    }

    fn restore(item: TrashItem) -> Result<(), String> {
        let dest = gio::File::for_path(&item.original_path);
        item.file
            .move_(
                &dest,
                gio::FileCopyFlags::NONE,
                gio::Cancellable::NONE,
                None,
            )
            .map_err(err_str)
    }

    fn trash<P: AsRef<Path>>(path: P) -> Result<(), String> {
        gio::File::for_path(path)
            .trash(gio::Cancellable::NONE)
            .map_err(err_str)
    }

    fn scan(sizes: IconSizes) -> Vec<Item> {
        let entries = match Self::list() {
            Ok(ok) => ok,
            Err(err) => {
                log::error!("failed to enumerate trash: {}", err);
                return Vec::new();
            }
        };

        let mut items = Vec::with_capacity(entries.len());
        for entry in entries {
            let size = entry.size;
            items.push(item_from_trash_entry(entry, size, sizes))
        }

        items
    }

    fn scan_search<F: Fn(SearchItem) -> bool + Sync>(callback: F, query: &SearchQuery) {
        let entries = match Self::list() {
            Ok(entries) => entries,
            Err(err) => {
                log::warn!("failed to read trash items: {err}");
                return;
            }
        };

        for entry in entries {
            let name = entry.name.to_string_lossy();
            let size = entry.size;
            let (is_dir, bytes) = match size {
                TrashItemSize::Bytes(bytes) => (false, bytes),
                TrashItemSize::Entries(_) => (true, 0),
            };
            let original_folder = entry.original_path.parent().unwrap_or(Path::new("/"));
            let facts = EntryFacts {
                name: &name,
                is_dir,
                size: bytes,
                modified: None,
                created: None,
            };
            if query.matches_name(&name)
                && query.matches_folder(Path::new("/"), original_folder)
                && query.matches_filters(&facts)
                && !callback(SearchItem::Trash(entry, size))
            {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trashed_folder_with_a_non_ascii_name_gives_the_original_path_of_its_child() {
        let dir = tempfile::tempdir().unwrap();
        let trash = dir.path().join("Trash");
        let child = trash.join("files/notes/sub/a.txt");
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        fs::create_dir_all(trash.join("info")).unwrap();
        fs::write(
            trash.join("info/notes.trashinfo"),
            "[Trash Info]\nPath=/home/u/%D0%BD%D0%BE%D1%82%D0%B0%20%231\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();

        assert_eq!(
            original_path_for_trash_child(&child),
            Some(PathBuf::from("/home/u/нота #1/sub/a.txt"))
        );
    }
}
