// SPDX-License-Identifier: GPL-3.0-only

use cosmic::widget::icon;
use mime_guess::Mime;
use rustc_hash::FxHashMap;
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

pub const FALLBACK_MIME_ICON: &str = "text-x-generic";

#[derive(Debug, Eq, Hash, PartialEq)]
struct MimeIconKey {
    mime: Mime,
    size: u16,
}

/// The system's MIME types. Kept apart from the icons, whose lock would otherwise be held
/// while a file is read to guess its type, and with it any window that draws an icon.
pub static SHARED_MIME_INFO: LazyLock<xdg_mime::SharedMimeInfo> =
    LazyLock::new(xdg_mime::SharedMimeInfo::new);

#[derive(Default)]
struct MimeIconCache {
    cache: FxHashMap<MimeIconKey, Option<icon::Handle>>,
}

impl MimeIconCache {
    fn get(&mut self, key: MimeIconKey) -> Option<icon::Handle> {
        self.cache
            .entry(key)
            .or_insert_with_key(|key| {
                let mut icon_names = SHARED_MIME_INFO.lookup_icon_names(&key.mime);
                if icon_names.is_empty() {
                    return None;
                }
                let icon_name = icon_names.remove(0);
                // The theme may have none of them, such as the COSMIC one for a broken link
                let fallback_names = icon_names
                    .into_iter()
                    .map(std::borrow::Cow::from)
                    .chain([FALLBACK_MIME_ICON.into()])
                    .collect();
                let named = icon::from_name(icon_name)
                    .prefer_svg(true)
                    .size(key.size)
                    .fallback(Some(icon::IconFallback::Names(fallback_names)));
                Some(named.handle())
            })
            .clone()
    }
}

static MIME_ICON_CACHE: LazyLock<Mutex<MimeIconCache>> =
    LazyLock::new(|| Mutex::new(MimeIconCache::default()));

pub fn mime_for_path(
    path: impl AsRef<Path>,
    metadata_opt: Option<&fs::Metadata>,
    remote: bool,
) -> Mime {
    // The supplied link metadata already gives the type. Opening its target can block.
    if metadata_opt.is_some_and(fs::Metadata::is_symlink) {
        return "inode/symlink".parse().unwrap();
    }
    let path = path.as_ref();
    let mut gb = SHARED_MIME_INFO.guess_mime_type();
    gb.zero_size(false);
    // Given only a path, the library ignores a name that is not Unicode and goes by the content
    if let Some(file_name) = path.file_name() {
        gb.file_name(&file_name.to_string_lossy());
    }
    if !remote {
        gb.path(path);
    }
    if let Some(metadata) = metadata_opt {
        gb.metadata(metadata.clone());
    }
    let guess = gb.guess();
    let guessed_mime = guess.mime_type();

    /// Checks if the `Mime` is a special variant returned by `xdg-mime`.
    /// This includes directories, symlinks and zerosize files, which are returned as uncertain.
    fn is_special_mime(mime: &Mime) -> bool {
        *mime == "inode/directory" || *mime == "inode/symlink" || *mime == "application/x-zerosize"
    }

    // `xdg-mime-rs` sets the guess to uncertain if it returns special mime types.
    // The guess could also be uncertain on platforms without shared-mime-info.
    // Try mime_guess, but only if it is not one of the special mime types.
    if guess.uncertain() && (remote || !is_special_mime(guessed_mime)) {
        mime_guess::from_path(path).first_or_octet_stream()
    } else {
        guessed_mime.clone()
    }
}

pub fn mime_icon(mime: Mime, size: u16) -> icon::Handle {
    let mut mime_icon_cache = MIME_ICON_CACHE.lock().unwrap();
    match mime_icon_cache.get(MimeIconKey { mime, size }) {
        Some(handle) => handle,
        None => icon::from_name(FALLBACK_MIME_ICON)
            .prefer_svg(true)
            .size(size)
            .handle(),
    }
}

pub fn parent_mime_types(mime: &Mime) -> Option<Vec<Mime>> {
    SHARED_MIME_INFO.get_parents_aliased(mime)
}

pub fn is_mime_subclass_of(mime_type: &Mime, base: &Mime) -> bool {
    SHARED_MIME_INFO.mime_type_subclass(mime_type, base)
}
