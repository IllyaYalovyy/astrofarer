use regex::Regex;
use std::fs;

use crate::item::SearchItem;
use crate::location::SearchLocation;
use crate::scan::uri_to_path;
use crate::trash::{Trash, TrashExt};

/// MIME top-level types that `type:` accepts as a category, such as `type:image`.
const MIME_CATEGORIES: &[&str] = &[
    "application",
    "audio",
    "font",
    "image",
    "model",
    "text",
    "video",
];

#[derive(Clone, Debug, PartialEq)]
enum TypeFilter {
    Folder,
    File,
    /// A MIME top-level type, such as `image`.
    Category(String),
    /// A full MIME type, such as `image/png`.
    Mime(String),
    /// A file name extension without the leading dot, such as `pdf` or `tar.gz`.
    Extension(String),
}

impl TypeFilter {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim_start_matches('.').to_ascii_lowercase();
        Some(match value.as_str() {
            "" => return None,
            "folder" | "folders" | "dir" | "directory" => Self::Folder,
            "file" | "files" => Self::File,
            category if MIME_CATEGORIES.contains(&category) => Self::Category(value),
            mime => match mime.split_once('/') {
                Some((category, "*")) if !category.is_empty() => {
                    Self::Category(category.to_string())
                }
                Some((category, subtype)) if !category.is_empty() && !subtype.is_empty() => {
                    Self::Mime(value)
                }
                Some(_) => return None,
                None => Self::Extension(value),
            },
        })
    }

    fn matches(&self, name: &str, is_dir: bool) -> bool {
        match self {
            Self::Folder => is_dir,
            Self::File => !is_dir,
            _ if is_dir => false,
            Self::Category(category) => mime_guess::from_path(name)
                .iter()
                .any(|mime| mime.type_().as_str().eq_ignore_ascii_case(category)),
            Self::Mime(essence) => mime_guess::from_path(name)
                .iter()
                .any(|mime| mime.essence_str().eq_ignore_ascii_case(essence)),
            Self::Extension(extension) => {
                let name = name.to_ascii_lowercase();
                name.len() > extension.len() + 1
                    && name.ends_with(extension.as_str())
                    && name[..name.len() - extension.len()].ends_with('.')
            }
        }
    }
}

/// Parses a size such as `512`, `10MB`, `1.5GB` or `4KiB` into bytes. Units
/// without `i` are decimal, as Astrofarer shows sizes.
fn parse_size(value: &str) -> Option<u64> {
    let split = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let multiplier: u64 = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1_000,
        "m" | "mb" => 1_000_000,
        "g" | "gb" => 1_000_000_000,
        "t" | "tb" => 1_000_000_000_000,
        "kib" => 1 << 10,
        "mib" => 1 << 20,
        "gib" => 1 << 30,
        "tib" => 1 << 40,
        _ => return None,
    };
    if number.is_empty() || number.starts_with('.') || number.ends_with('.') {
        return None;
    }
    if number.contains('.') {
        let bytes = number.parse::<f64>().ok()? * multiplier as f64;
        (bytes.is_finite() && bytes <= u64::MAX as f64).then(|| bytes.round() as u64)
    } else {
        number.parse::<u64>().ok()?.checked_mul(multiplier)
    }
}

/// A filename search with optional filters, parsed from the search term.
///
/// Words of the form `type:VALUE[,VALUE…]` keep results of any listed type: a
/// file name extension (`pdf`, `.tar.gz`), a MIME type (`image/png`), a MIME
/// category (`image`, `audio`, `video`, `text`, …), `file` or `folder`.
/// Words of the form `size>=N`, `size<=N`, `size>N` or `size<N` keep files
/// within that size and drop folders. All filters must match. The remaining
/// words are matched as one case-insensitive part of the name; without them,
/// every name matches. Words that are not valid filters are part of the name.
#[derive(Clone, Debug)]
pub struct SearchQuery {
    name: Regex,
    types: Vec<TypeFilter>,
    /// Smallest size kept, in bytes.
    min_size: Option<u64>,
    /// Size from which files are dropped, in bytes.
    max_size_exclusive: Option<u64>,
}

impl SearchQuery {
    /// Parses `term`, or returns `None` if it searches for nothing.
    pub fn parse(term: &str) -> Option<Self> {
        let mut types = Vec::new();
        let mut min_size: Option<u64> = None;
        let mut max_size_exclusive: Option<u64> = None;
        let mut name_words = Vec::new();
        let mut has_filter = false;

        for word in term.split_whitespace() {
            let lower = word.to_ascii_lowercase();
            if let Some(values) = lower.strip_prefix("type:") {
                let parsed: Option<Vec<_>> = values.split(',').map(TypeFilter::parse).collect();
                if let Some(parsed) = parsed {
                    types.extend(parsed);
                    has_filter = true;
                    continue;
                }
            } else if let Some(rest) = lower.strip_prefix("size") {
                let bound = if let Some(value) = rest.strip_prefix(">=") {
                    parse_size(value).map(|size| (Some(size), None))
                } else if let Some(value) = rest.strip_prefix("<=") {
                    parse_size(value).map(|size| (None, Some(size.saturating_add(1))))
                } else if let Some(value) = rest.strip_prefix('>') {
                    parse_size(value).map(|size| (Some(size.saturating_add(1)), None))
                } else if let Some(value) = rest.strip_prefix('<') {
                    parse_size(value).map(|size| (None, Some(size)))
                } else {
                    None
                };
                if let Some((min, max)) = bound {
                    if let Some(min) = min {
                        min_size = Some(min_size.map_or(min, |old| old.max(min)));
                    }
                    if let Some(max) = max {
                        max_size_exclusive =
                            Some(max_size_exclusive.map_or(max, |old| old.min(max)));
                    }
                    has_filter = true;
                    continue;
                }
            }
            name_words.push(word);
        }

        // Without filters the whole term is the name, exactly as typed.
        let name = if has_filter {
            name_words.join(" ")
        } else {
            term.to_string()
        };
        if name.is_empty() && !has_filter {
            return None;
        }

        let pattern = regex::escape(&name);
        let name = match regex::RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
        {
            Ok(ok) => ok,
            Err(err) => {
                log::warn!("failed to parse regex {pattern:?}: {err}");
                return None;
            }
        };

        Some(Self {
            name,
            types,
            min_size,
            max_size_exclusive,
        })
    }

    /// Whether the name part of the search matches `name`.
    pub fn matches_name(&self, name: &str) -> bool {
        self.name.is_match(name)
    }

    /// Whether an entry with a matching name passes the type and size filters.
    /// `size` is in bytes and ignored for folders.
    pub fn matches_filters(&self, name: &str, is_dir: bool, size: u64) -> bool {
        if !self.types.is_empty() && !self.types.iter().any(|ty| ty.matches(name, is_dir)) {
            return false;
        }
        if self.min_size.is_some() || self.max_size_exclusive.is_some() {
            if is_dir {
                return false;
            }
            if self.min_size.is_some_and(|min| size < min)
                || self.max_size_exclusive.is_some_and(|max| size >= max)
            {
                return false;
            }
        }
        true
    }

    fn matches_metadata(&self, name: &str, metadata: &fs::Metadata) -> bool {
        self.matches_filters(name, metadata.is_dir(), metadata.len())
    }
}

pub fn scan_search<F: Fn(SearchItem) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    callback: F,
) {
    let Some(query) = SearchQuery::parse(term) else {
        return;
    };

    match search_location {
        SearchLocation::Path(tab_path) => {
            ignore::WalkBuilder::new(tab_path)
                .standard_filters(false)
                .hidden(!show_hidden)
                //TODO: only use this on supported targets
                .same_file_system(true)
                .build_parallel()
                .run(|| {
                    Box::new(|entry_res| {
                        let Ok(entry) = entry_res else {
                            // Skip invalid entries
                            return ignore::WalkState::Skip;
                        };

                        let Some(file_name) = entry.file_name().to_str() else {
                            // Skip anything with an invalid name
                            return ignore::WalkState::Skip;
                        };

                        if query.matches_name(file_name) {
                            let path = entry.path();

                            let metadata = match entry.metadata() {
                                Ok(ok) => ok,
                                Err(err) => {
                                    log::warn!(
                                        "failed to read metadata for entry at {}: {}",
                                        path.display(),
                                        err
                                    );
                                    return ignore::WalkState::Continue;
                                }
                            };

                            if query.matches_metadata(file_name, &metadata)
                                && !callback(SearchItem::Path(
                                    path.to_path_buf(),
                                    file_name.to_string(),
                                    metadata,
                                ))
                            {
                                return ignore::WalkState::Quit;
                            }
                        }

                        ignore::WalkState::Continue
                    })
                });
        }
        SearchLocation::Recents => {
            let recent_files = match recently_used_xbel::parse_file() {
                Ok(recent_files) => recent_files,
                Err(err) => {
                    log::warn!("Error reading recent files: {err:?}");
                    return;
                }
            };

            for bookmark in recent_files.bookmarks {
                let path = uri_to_path(bookmark.href);
                if let Some(path) = path
                    && path.exists()
                {
                    let file_name = path.file_name();
                    if let Some(file_name) = file_name {
                        let file_name = file_name.to_string_lossy();
                        if query.matches_name(&file_name) {
                            match path.metadata() {
                                Ok(metadata) => {
                                    if query.matches_metadata(&file_name, &metadata)
                                        && !callback(SearchItem::Path(
                                            path.to_path_buf(),
                                            file_name.to_string(),
                                            metadata,
                                        ))
                                    {
                                        break;
                                    }
                                }
                                Err(err) => {
                                    log::warn!(
                                        "failed to read metadata for entry at {}: {}",
                                        path.display(),
                                        err
                                    );
                                }
                            };
                        }
                    }
                }
            }
        }
        SearchLocation::Trash => {
            Trash::scan_search(callback, &query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Searches `root` for `term` and returns the found paths relative to it.
    fn search(root: &Path, term: &str) -> Vec<String> {
        let found = Mutex::new(Vec::<PathBuf>::new());
        scan_search(
            &SearchLocation::Path(root.to_path_buf()),
            term,
            false,
            |item| {
                let SearchItem::Path(path, ..) = item else {
                    panic!("a folder search found a trash item");
                };
                found.lock().unwrap().push(path);
                true
            },
        );
        let mut found: Vec<_> = found
            .into_inner()
            .unwrap()
            .iter()
            .map(|path| {
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        found
    }

    fn write(root: &Path, name: &str, size: usize) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; size]).unwrap();
    }

    /// A disposable tree with names, types and sizes around the filters' edges.
    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "report-small.pdf", 999);
        write(root, "report-low.pdf", 1_000);
        write(root, "report-mid.PDF", 5_000);
        write(root, "report-high.pdf", 10_000);
        write(root, "report-big.pdf", 10_001);
        write(root, "report-mid.txt", 5_000);
        write(root, "report-mid.png", 5_000);
        write(root, "notes-mid.pdf", 5_000);
        write(root, "pdf-report-mid", 5_000);
        write(root, "deep/er/report-nested.pdf", 2_000);
        write(root, "deep/report-photo.jpg", 3_000);
        write(root, ".hidden/report-hidden.pdf", 2_000);
        fs::create_dir_all(root.join("report-folder.pdf")).unwrap();
        fs::create_dir_all(root.join("reports")).unwrap();
        dir
    }

    #[test]
    fn combined_filters_return_only_matching_files() {
        let dir = tree();
        let root = dir.path();

        assert_eq!(
            search(root, "report type:pdf size>=1KB size<=10KB"),
            [
                "deep/er/report-nested.pdf",
                "report-high.pdf",
                "report-low.pdf",
                "report-mid.PDF",
            ]
        );
        assert_eq!(
            search(root, "REPORT Type:.PDF Size>1kb Size<10KB"),
            ["deep/er/report-nested.pdf", "report-mid.PDF"]
        );
        // Several types keep a file of any of them; a size drops folders.
        assert_eq!(
            search(root, "mid type:pdf,image size>=5000 size<=5000"),
            ["notes-mid.pdf", "report-mid.PDF", "report-mid.png"]
        );
        // Filters alone search every name.
        assert_eq!(
            search(root, "type:image size<4KB"),
            ["deep/report-photo.jpg"]
        );
        assert_eq!(
            search(root, "report type:folder"),
            ["report-folder.pdf", "reports"]
        );
        // Contradicting bounds find nothing.
        assert!(search(root, "report size>2KB size<2KB").is_empty());
    }

    #[test]
    fn searches_without_filters_are_unchanged() {
        let dir = tree();
        let root = dir.path();

        assert_eq!(search(root, "mid.pdf"), ["notes-mid.pdf", "report-mid.PDF"]);
        // The folder named like a PDF is still found by name.
        assert_eq!(search(root, "folder"), ["report-folder.pdf"]);
        assert!(search(root, "").is_empty());
        // Invalid filters are part of the name.
        assert!(search(root, "report size>lots").is_empty());
        assert!(search(root, "report type:").is_empty());
    }

    #[test]
    fn parses_sizes() {
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("512b"), Some(512));
        assert_eq!(parse_size("10k"), Some(10_000));
        assert_eq!(parse_size("10MB"), Some(10_000_000));
        assert_eq!(parse_size("1.5gb"), Some(1_500_000_000));
        assert_eq!(parse_size("2TB"), Some(2_000_000_000_000));
        assert_eq!(parse_size("4KiB"), Some(4_096));
        assert_eq!(parse_size("1MiB"), Some(1 << 20));
        assert_eq!(parse_size("1GiB"), Some(1 << 30));
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("MB"), None);
        assert_eq!(parse_size(".5MB"), None);
        assert_eq!(parse_size("5.MB"), None);
        assert_eq!(parse_size("1.2.3"), None);
        assert_eq!(parse_size("10XB"), None);
        assert_eq!(parse_size("-1"), None);
        assert_eq!(parse_size("99999999999TB"), None);
    }

    #[test]
    fn matches_types_and_size_bounds() {
        let query = SearchQuery::parse("type:tar.gz,text/plain,video/*").unwrap();
        assert!(query.matches_name("anything"));
        assert!(query.matches_filters("backup.TAR.GZ", false, 0));
        assert!(!query.matches_filters("backup.gz", false, 0));
        assert!(!query.matches_filters("tar.gz", false, 0));
        assert!(query.matches_filters("notes.txt", false, 0));
        assert!(query.matches_filters("clip.mp4", false, 0));
        assert!(!query.matches_filters("photo.png", false, 0));
        assert!(!query.matches_filters("notes.txt", true, 0));

        let query = SearchQuery::parse("size>10 size>=5 size<100 size<=200").unwrap();
        assert!(!query.matches_filters("a", false, 10));
        assert!(query.matches_filters("a", false, 11));
        assert!(query.matches_filters("a", false, 99));
        assert!(!query.matches_filters("a", false, 100));
        assert!(!query.matches_filters("a", true, 50));

        let query = SearchQuery::parse("size<0").unwrap();
        assert!(!query.matches_filters("empty", false, 0));

        let query = SearchQuery::parse("type:file").unwrap();
        assert!(query.matches_filters("a", false, 0));
        assert!(!query.matches_filters("a", true, 0));
    }
}
