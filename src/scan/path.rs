use std::cmp::Ordering;
use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};
#[cfg(feature = "gvfs")]
use std::sync::LazyLock;

use crate::config::IconSizes;
#[cfg(feature = "gvfs")]
use crate::item::GvfsInfo;
use crate::item::{self, FsKind, Item};
use crate::localize::LANGUAGE_SORTER;
use crate::regular_file;
use crate::trash::item_from_trash_child;

/// Larger `.hidden` files are ignored.
const HIDDEN_FILE_MAX_BYTES: u64 = 1000 * 1000;

/// The names listed in the `.hidden` file at `path`.
pub fn parse_hidden_file(path: &Path) -> Box<[String]> {
    let data = match regular_file::read(path, HIDDEN_FILE_MAX_BYTES) {
        Ok(data) => data,
        Err(err) => {
            log::warn!("ignoring {}: {}", path.display(), err);
            return Default::default();
        }
    };

    data.lines()
        .map_while(Result::ok)
        .filter_map(|line| {
            let line = line.trim();
            (!line.is_empty()).then_some(line.to_owned())
        })
        .collect()
}

/// What GIO is asked about each entry, comma separated.
#[cfg(feature = "gvfs")]
static GVFS_ATTRIBUTES: LazyLock<String> = LazyLock::new(|| {
    [
        gio::FILE_ATTRIBUTE_STANDARD_DISPLAY_NAME.as_str(),
        gio::FILE_ATTRIBUTE_TIME_MODIFIED.as_str(),
        gio::FILE_ATTRIBUTE_TIME_CREATED.as_str(),
        gio::FILE_ATTRIBUTE_STANDARD_SIZE.as_str(),
        gio::FILE_ATTRIBUTE_STANDARD_TYPE.as_str(),
        gio::FILE_ATTRIBUTE_STANDARD_IS_SYMLINK.as_str(),
        gio::FILE_ATTRIBUTE_STANDARD_NAME.as_str(),
        gio::FILE_ATTRIBUTE_OWNER_USER.as_str(),
        gio::FILE_ATTRIBUTE_UNIX_UID.as_str(),
        gio::FILE_ATTRIBUTE_UNIX_MODE.as_str(),
    ]
    .join(",")
});

/// The entries of the folder `path` of a gvfs mount, asked from its server.
#[cfg(feature = "gvfs")]
pub(super) fn list_gvfs(
    path: &Path,
    cancellable: Option<&gio::Cancellable>,
) -> Result<gio::FileEnumerator, glib::Error> {
    gio::prelude::FileExt::enumerate_children(
        &gio::File::for_path(path),
        GVFS_ATTRIBUTES.as_str(),
        gio::FileQueryInfoFlags::NONE,
        cancellable,
    )
}

/// The entry at `path` of a gvfs mount as its server knows it now, or `None` if it is gone.
#[cfg(feature = "gvfs")]
pub(super) fn query_gvfs(path: &Path) -> Option<GvfsInfo> {
    gio::prelude::FileExt::query_info(
        &gio::File::for_path(path),
        GVFS_ATTRIBUTES.as_str(),
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    )
    .inspect_err(|err| log::debug!("failed to query {}: {err}", path.display()))
    .ok()
    .map(GvfsInfo::from)
}

pub fn scan_path(tab_path: &PathBuf, sizes: IconSizes) -> Vec<Item> {
    let mut items = Vec::new();
    let mut hidden_files = Box::from([]);
    let mut remote_scannable = false;

    #[cfg(feature = "gvfs")]
    {
        if let Ok(path_meta) = fs::metadata(tab_path)
            && FsKind::new(&path_meta) == FsKind::Gvfs
        {
            match list_gvfs(tab_path, None) {
                Ok(res) => {
                    remote_scannable = true;
                    items = res
                        .filter_map(|file| {
                            let info = GvfsInfo::from(file.ok()?);
                            Some(item::item_from_gvfs_info(
                                tab_path.join(&info.name),
                                info,
                                sizes,
                            ))
                        })
                        .collect();
                }
                Err(err) => {
                    log::warn!(
                        "could not enumerate {} via gio: {}",
                        tab_path.display(),
                        err
                    );
                }
            }
        }
    }

    if !remote_scannable {
        match fs::read_dir(tab_path) {
            Ok(entries) => {
                let trash = crate::trash::is_trash_path(tab_path);
                items = entries
                    .filter_map(|entry_res| {
                        let entry = entry_res
                            .inspect_err(|err| {
                                log::warn!(
                                    "failed to read entry in {}: {}",
                                    tab_path.display(),
                                    err
                                )
                            })
                            .ok()?;

                        let path = entry.path();

                        let name = entry
                            .file_name()
                            .into_string()
                            .inspect_err(|name_os| {
                                log::warn!(
                                    "failed to parse entry at {}: {:?} is not valid UTF-8",
                                    path.display(),
                                    name_os
                                )
                            })
                            .ok()?;

                        if name == ".hidden" {
                            hidden_files = parse_hidden_file(&path);
                        }

                        // A link whose target cannot be read is listed as itself
                        let metadata = fs::metadata(&path)
                            .or_else(|_| fs::symlink_metadata(&path))
                            .inspect_err(|err| {
                                log::warn!(
                                    "failed to read metadata for entry at {}: {}",
                                    path.display(),
                                    err
                                )
                            })
                            .ok()?;

                        if trash {
                            item_from_trash_child(path, name, metadata, sizes)
                        } else {
                            Some(item::item_from_entry(path, name, metadata, sizes))
                        }
                    })
                    .collect();
            }
            Err(err) => {
                log::warn!("failed to read directory {}: {}", tab_path.display(), err);
            }
        }
    }
    items.sort_unstable_by(|a, b| match (a.metadata.is_dir(), b.metadata.is_dir()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => LANGUAGE_SORTER.compare(&a.display_name, &b.display_name),
    });
    for item in &mut items {
        if hidden_files.contains(&item.name) {
            item.hidden = true;
        }
    }
    items
}
