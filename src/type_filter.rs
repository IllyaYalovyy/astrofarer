//! The file types a file dialog was asked for.

use mime_guess::{Mime, mime};
use std::fs;
use std::path::Path;

use crate::dialog::DialogFilterPattern;
use crate::item::{Item, entry_mime};
use crate::mime_icon;

/// The patterns of a dialog's active filter, ready to match.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TypeFilter {
    globs: Vec<glob::Pattern>,
    mimes: Vec<Mime>,
}

impl TypeFilter {
    pub(crate) fn new(patterns: &[DialogFilterPattern]) -> Self {
        let mut globs = Vec::new();
        let mut mimes = Vec::new();
        for pattern in patterns {
            match pattern {
                DialogFilterPattern::Glob(value) => match glob::Pattern::new(value) {
                    Ok(glob) => globs.push(glob),
                    Err(err) => log::warn!("failed to parse glob {value:?}: {err}"),
                },
                DialogFilterPattern::Mime(value) => match value.parse::<Mime>() {
                    Ok(parsed) => mimes.push(parsed),
                    Err(err) => log::warn!("failed to parse mime {value:?}: {err}"),
                },
            }
        }
        Self { globs, mimes }
    }

    pub(crate) fn admits_item(&self, item: &Item) -> bool {
        self.admits(item.metadata.is_dir(), &item.name, || item.mime.clone())
    }

    /// Whether the dialog offers the file at `path`. Asks the drive.
    pub(crate) fn admits_file(&self, path: &Path) -> bool {
        let (Some(name), Ok(metadata)) = (path.file_name(), fs::metadata(path)) else {
            return false;
        };
        self.admits(metadata.is_dir(), &name.to_string_lossy(), || {
            entry_mime(path, &metadata)
        })
    }

    /// Whether the dialog offers this entry. Folders always are, to be browsed. `mime` is
    /// asked for only if the answer depends on it, as finding it can read the file.
    pub(crate) fn admits(&self, is_dir: bool, name: &str, mime: impl FnOnce() -> Mime) -> bool {
        if is_dir || self.globs.iter().any(|glob| glob.matches(name)) {
            return true;
        }
        if self.mimes.is_empty() {
            return false;
        }
        let mime = mime();
        self.mimes.iter().any(|wanted| {
            if wanted.subtype() == mime::STAR {
                wanted.type_() == mime.type_()
            } else {
                *wanted == mime || mime_icon::is_mime_subclass_of(&mime, wanted)
            }
        })
    }
}
