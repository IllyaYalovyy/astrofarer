// SPDX-License-Identifier: GPL-3.0-only

//! The "New document" menu: the files of the XDG Templates directory.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use cosmic::widget::menu::{self, action::MenuAction};

use crate::app::Action;
use crate::fl;
use crate::localize::LANGUAGE_SORTER;

/// Subfolders deeper than this are not offered
const MAX_DEPTH: usize = 3;
/// Most templates offered, so that a crowded folder cannot flood the menu
const MAX_TEMPLATES: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
enum Entry {
    Template { label: String, index: usize },
    Folder { label: String, entries: Vec<Self> },
}

/// The templates offered. They are read again when a window gains the focus and on a right click.
#[derive(Debug, Default)]
pub struct Templates {
    /// Changes with the list, so that an entry of a menu built from an older list does nothing
    generation: u32,
    list: TemplateList,
}

/// The templates in a folder.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TemplateList {
    paths: Vec<PathBuf>,
    entries: Vec<Entry>,
}

impl TemplateList {
    fn in_dir(dir: Option<&Path>) -> Self {
        let mut paths = Vec::new();
        let entries = dir.map_or_else(Vec::new, |dir| scan(dir, 0, &mut paths));
        Self { paths, entries }
    }
}

/// For views that offer no templates, such as the file chooser
pub static NO_TEMPLATES: Templates = Templates {
    generation: 0,
    list: TemplateList {
        paths: Vec::new(),
        entries: Vec::new(),
    },
};

impl Templates {
    /// Reads the configured Templates directory. The answer goes to [`Self::replace`].
    pub fn read() -> TemplateList {
        let home = dirs::home_dir();
        // xdg-user-dirs disables a directory by pointing it at home
        let dir = dirs::template_dir().filter(|dir| Some(dir) != home.as_ref());
        TemplateList::in_dir(dir.as_deref())
    }

    /// The templates in `dir`.
    #[cfg(test)]
    pub(crate) fn from_dir(dir: &Path) -> Self {
        let mut templates = Self::default();
        templates.load(Some(dir));
        templates
    }

    /// What the menu entry for `path` chooses.
    #[cfg(test)]
    pub(crate) fn action_for(&self, path: &Path) -> Option<Action> {
        let index = self.list.paths.iter().position(|known| known == path)?;
        Some(Action::NewFromTemplate(self.generation, index))
    }

    /// Reads the templates in `dir`, or none.
    #[cfg(test)]
    pub(crate) fn load(&mut self, dir: Option<&Path>) {
        self.replace(TemplateList::in_dir(dir));
    }

    /// Offers `list`.
    pub(crate) fn replace(&mut self, list: TemplateList) {
        if list != self.list {
            self.generation = self.generation.wrapping_add(1);
            self.list = list;
        }
    }

    /// The template an entry of the current menu stands for.
    pub fn get(&self, generation: u32, index: usize) -> Option<&Path> {
        if generation == self.generation {
            self.list.paths.get(index).map(PathBuf::as_path)
        } else {
            None
        }
    }

    /// "New document", with a submenu of the templates, unless there are none.
    pub fn menu_item<A: MenuAction>(
        &self,
        action: impl Fn(Action) -> A + Copy,
    ) -> Option<menu::Item<A, String>> {
        (!self.list.entries.is_empty()).then(|| {
            menu::Item::Folder(fl!("new-document"), self.items(&self.list.entries, action))
        })
    }

    fn items<A: MenuAction>(
        &self,
        entries: &[Entry],
        action: impl Fn(Action) -> A + Copy,
    ) -> Vec<menu::Item<A, String>> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Template { label, index } => menu::Item::Button(
                    label.clone(),
                    None,
                    action(Action::NewFromTemplate(self.generation, *index)),
                ),
                Entry::Folder { label, entries } => {
                    menu::Item::Folder(label.clone(), self.items(entries, action))
                }
            })
            .collect()
    }
}

/// The templates in `dir`, subfolders first, each sorted by name. Their paths are added to
/// `paths`, which the entries index.
fn scan(dir: &Path, depth: usize, paths: &mut Vec<PathBuf>) -> Vec<Entry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in read_dir.flatten() {
        // A name that is not text could neither be shown nor numbered
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Hidden files and backups
        if name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        let path = entry.path();
        // A link to a file is followed, a link to a folder is not, so nothing can loop
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            folders.push((name, path));
        } else if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            files.push((name, path));
        }
    }
    let by_name = |(a, _): &(String, PathBuf), (b, _): &(String, PathBuf)| -> Ordering {
        LANGUAGE_SORTER.compare(a, b).then_with(|| a.cmp(b))
    };
    folders.sort_by(by_name);
    files.sort_by(by_name);

    let mut entries = Vec::new();
    if depth < MAX_DEPTH {
        for (label, path) in folders {
            let inner = scan(&path, depth + 1, paths);
            if !inner.is_empty() {
                entries.push(Entry::Folder {
                    label,
                    entries: inner,
                });
            }
        }
    }
    let stem = |name: &str| -> String {
        Path::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name)
            .to_owned()
    };
    for (name, path) in &files {
        if paths.len() >= MAX_TEMPLATES {
            break;
        }
        // Without its extension, unless another template has the same stem
        let label = stem(name);
        let shared = files
            .iter()
            .filter(|(other, _)| stem(other) == label)
            .count()
            > 1;
        entries.push(Entry::Template {
            label: if shared { name.clone() } else { label },
            index: paths.len(),
        });
        paths.push(path.clone());
    }
    entries
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// The labels of `entries`, with those of folders followed by their contents in brackets.
    fn labels(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                Entry::Template { label, .. } => label.clone(),
                Entry::Folder { label, entries } => {
                    format!("{label} [{}]", labels(entries).join(", "))
                }
            })
            .collect()
    }

    #[test]
    fn lists_files_and_subfolders_of_the_templates_directory() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::write(dir.join("Text file.txt"), "text")?;
        fs::write(dir.join("Notes.md"), "# notes")?;
        fs::write(dir.join("Notes.txt"), "notes")?;
        fs::write(dir.join("Script.sh"), "#!/bin/sh\n")?;
        fs::write(dir.join(".hidden"), "")?;
        fs::write(dir.join("backup.txt~"), "")?;
        fs::create_dir(dir.join("Office"))?;
        fs::write(dir.join("Office/Sheet.ods"), "")?;
        fs::create_dir(dir.join("Empty"))?;
        symlink(dir.join("Text file.txt"), dir.join("Linked.txt"))?;
        // A link back up would loop if followed
        symlink(dir, dir.join("Loop"))?;
        symlink(dir.join("missing"), dir.join("Dangling.txt"))?;

        let mut templates = Templates::default();
        templates.load(Some(dir));
        assert_eq!(
            labels(&templates.list.entries),
            [
                "Office [Sheet]",
                "Linked",
                "Notes.md",
                "Notes.txt",
                "Script",
                "Text file"
            ]
        );
        let index_of = |templates: &Templates, name: &str| {
            templates
                .list
                .paths
                .iter()
                .position(|path| path.ends_with(name))
        };
        let generation = templates.generation;
        let sheet = index_of(&templates, "Sheet.ods").expect("a sheet template");
        assert_eq!(
            templates.get(generation, sheet),
            Some(dir.join("Office/Sheet.ods").as_path())
        );

        // Nothing changed, so the menu stays valid
        templates.load(Some(dir));
        assert_eq!(templates.generation, generation);

        // A menu built before the list changed chooses nothing
        fs::write(dir.join("Another.txt"), "")?;
        templates.load(Some(dir));
        assert_ne!(templates.generation, generation);
        assert_eq!(templates.get(generation, sheet), None);
        let another = index_of(&templates, "Another.txt").expect("the added template");
        assert_eq!(
            templates.get(templates.generation, another),
            Some(dir.join("Another.txt").as_path())
        );
        Ok(())
    }

    #[test]
    fn no_directory_offers_nothing() {
        let mut templates = Templates::default();
        templates.load(Some(Path::new("/nonexistent/templates")));
        assert!(templates.list.entries.is_empty());
        templates.load(None);
        assert!(templates.list.entries.is_empty());
        assert!(templates.menu_item(|action| action).is_none());
    }
}
