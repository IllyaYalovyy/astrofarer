use gio::glib::translate::ToGlibPtr;
use gio::prelude::*;
use mime_guess::mime;
use std::ffi::{CStr, OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::IconSizes;
use crate::err_str;
use crate::item::{Item, ItemMetadata, ItemState, ItemThumbnail, SearchItem, folder_icon};
use crate::large_image::get_image_dimensions;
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

/// The bytes of a byte string attribute. GIO's string form of it escapes every byte outside
/// printable ASCII, and the binding's byte string getter assumes UTF-8, which a path need not be.
fn byte_string(info: &gio::FileInfo, attribute: &CStr) -> Option<OsString> {
    // SAFETY: GIO returns null or a string owned by `info`, which is copied while `info` lives.
    unsafe {
        let value = gio::ffi::g_file_info_get_attribute_byte_string(
            info.to_glib_none().0,
            attribute.as_ptr(),
        );
        (!value.is_null()).then(|| OsStr::from_bytes(CStr::from_ptr(value).to_bytes()).to_owned())
    }
}

/// The instant of a deletion date, which Trash stores as local clock time. A time that the clock
/// showed twice is taken as its second occurrence, so that no entry seems older than it is and
/// Undo does not pass over a file deleted in the repeated hour.
fn deletion_time(date: &str, zone: jiff::tz::TimeZone) -> Result<SystemTime, jiff::Error> {
    let local = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S", date)?;
    Ok(zone.to_ambiguous_zoned(local).later()?.timestamp().into())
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
        .then(|| path_opt.and_then(|path| get_image_dimensions(path)))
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

            let Some(original_path) = byte_string(&info, c"trash::orig-path").map(PathBuf::from)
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
                    match deletion_time(&deletion_date, jiff::tz::TimeZone::system()) {
                        Ok(time) => time_deleted = Some(time),
                        Err(err) => {
                            log::error!("failed to read deletion date {}: {}", deletion_date, err);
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
    use crate::operation::{Controller, Operation};
    use crate::trash::just_trashed;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    fn entry(original_path: &str, stored_as: &str, deleted: u64) -> TrashItem {
        TrashItem {
            file: gio::File::for_path(stored_as),
            name: OsString::from("a.txt"),
            original_path: PathBuf::from(original_path),
            size: TrashItemSize::Bytes(0),
            time_deleted: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(deleted)),
        }
    }

    #[test]
    fn undo_takes_the_entry_just_deleted_in_either_listing_order() {
        let old = entry("/home/u/a.txt", "/trash/a.txt", 100);
        let new = entry("/home/u/a.txt", "/trash/a.2.txt", 200);
        let other = entry("/home/u/b.txt", "/trash/b.txt", 200);
        let paths = [PathBuf::from("/home/u/a.txt"), "/home/u/b.txt".into()];
        // The delete began within the second the entries are dated
        let since = SystemTime::UNIX_EPOCH + Duration::from_millis(200_900);

        for entries in [
            vec![old.clone(), new.clone(), other.clone()],
            vec![other.clone(), new.clone(), old.clone()],
        ] {
            assert_eq!(
                just_trashed(entries, &paths, since),
                (vec![new.clone(), other.clone()], Vec::new())
            );
        }

        // Both are recent enough: the newer one wins
        let since = SystemTime::UNIX_EPOCH + Duration::from_secs(50);
        for entries in [[old.clone(), new.clone()], [new.clone(), old.clone()]] {
            assert_eq!(
                just_trashed(entries.into(), &paths[..1], since).0,
                std::slice::from_ref(&new)
            );
        }
    }

    #[test]
    fn undo_does_not_take_an_entry_older_than_the_delete() {
        let old = entry("/home/u/a.txt", "/trash/a.txt", 100);
        let path = PathBuf::from("/home/u/a.txt");

        assert_eq!(
            just_trashed(
                vec![old],
                std::slice::from_ref(&path),
                SystemTime::UNIX_EPOCH + Duration::from_secs(200),
            ),
            (Vec::new(), vec![path])
        );
    }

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

    #[test]
    fn undo_finds_a_file_deleted_in_the_hour_the_clock_repeats() {
        let zone = jiff::tz::TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 02:30 for the second time, after summer time has ended
        let since: jiff::Timestamp = "2026-10-25T01:30:00Z".parse().unwrap();
        let path = PathBuf::from("/home/u/a.txt");
        let mut deleted = entry("/home/u/a.txt", "/trash/a.txt", 0);
        deleted.time_deleted = Some(deletion_time("2026-10-25T02:30:00", zone).unwrap());

        assert_eq!(
            just_trashed(vec![deleted.clone()], &[path], since.into()),
            (vec![deleted], Vec::new())
        );
    }

    #[test_log::test(compio::test)]
    async fn restoring_brings_back_what_it_can_and_names_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let entries: Vec<TrashItem> = ["taken.txt", "free.txt"]
            .into_iter()
            .map(|name| {
                let stored = dir.path().join(format!("stored-{name}"));
                fs::write(&stored, "deleted").unwrap();
                let original = dir.path().join(name);
                entry(original.to_str().unwrap(), stored.to_str().unwrap(), 0)
            })
            .collect();
        fs::write(dir.path().join("taken.txt"), "appeared since").unwrap();
        let (tx, _rx) = cosmic::iced::futures::channel::mpsc::channel(1);

        let controller = Controller::default();

        let error = Operation::Restore {
            items: entries,
            missing: vec![dir.path().join("gone.txt")],
        }
        .perform(&Arc::new(Mutex::new(tx)), controller.clone())
        .await
        .unwrap_err();

        // Otherwise the window takes the job for cancelled and shows no error
        assert!(controller.is_failed());
        let text = error.to_string();
        assert!(
            text.contains("gone.txt") && text.contains("taken.txt"),
            "{text}"
        );
        assert!(!text.contains("free.txt"), "{text}");
        assert_eq!(
            error.selection.unwrap().selected,
            [dir.path().join("free.txt")]
        );
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("taken.txt"), "appeared since");
        assert_eq!(read("stored-taken.txt"), "deleted");
        assert_eq!(read("free.txt"), "deleted");
    }
}
