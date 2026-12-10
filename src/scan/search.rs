use regex::Regex;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Bytes read from a file at a time by a content search.
const CONTENT_CHUNK: usize = 64 * 1024;

/// A phrase searched in file contents, matched case-insensitively.
#[derive(Clone, Debug)]
struct ContentPhrase {
    regex: regex::bytes::Regex,
    /// Longest match in bytes; a UTF-8 character has at most 4.
    max_len: usize,
}

impl ContentPhrase {
    fn new(phrase: &str) -> Option<Self> {
        let pattern = regex::escape(phrase);
        match regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
        {
            Ok(regex) => Some(Self {
                regex,
                max_len: phrase.chars().count() * 4,
            }),
            Err(err) => {
                log::warn!("failed to parse regex {pattern:?}: {err}");
                None
            }
        }
    }
}

/// Whether `path` is a plain text file containing every phrase. The file is read
/// in chunks, so its size does not matter. Reading stops without a match at the
/// first chunk holding a NUL byte, which marks binary data. Returns `Ok(false)`
/// once `cancelled` is set.
fn file_contains(
    path: &Path,
    phrases: &[ContentPhrase],
    cancelled: &AtomicBool,
) -> io::Result<bool> {
    let mut file = fs::File::open(path)?;
    // Keep enough of the previous chunk to find a phrase split across chunks.
    let overlap = phrases
        .iter()
        .map(|phrase| phrase.max_len)
        .max()
        .unwrap_or(0)
        .saturating_sub(1);
    let mut found = vec![false; phrases.len()];
    let mut buf = Vec::with_capacity(CONTENT_CHUNK + overlap);
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let kept = buf.len();
        buf.resize(kept + CONTENT_CHUNK, 0);
        let read = match file.read(&mut buf[kept..]) {
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                buf.truncate(kept);
                continue;
            }
            Err(err) => return Err(err),
        };
        buf.truncate(kept + read);
        if read == 0 || buf[kept..].contains(&0) {
            return Ok(false);
        }
        for (phrase, found) in phrases.iter().zip(found.iter_mut()) {
            if !*found && phrase.regex.is_match(&buf) {
                *found = true;
            }
        }
        if found.iter().all(|found| *found) {
            return Ok(true);
        }
        buf.drain(..buf.len().saturating_sub(overlap));
    }
}

/// Splits a search term into words at whitespace. `content:"…"` is one word up
/// to the closing quote, or to the end of the term without one.
fn split_words(term: &str) -> Vec<&str> {
    const CONTENT_QUOTE: &str = "content:\"";
    let mut words = Vec::new();
    let mut rest = term.trim_start();
    while !rest.is_empty() {
        let end = if rest
            .get(..CONTENT_QUOTE.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(CONTENT_QUOTE))
        {
            rest[CONTENT_QUOTE.len()..]
                .find('"')
                .map_or(rest.len(), |quote| CONTENT_QUOTE.len() + quote + 1)
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        words.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    words
}

/// A filename search with optional filters, parsed from the search term.
///
/// Words of the form `type:VALUE[,VALUE…]` keep results of any listed type: a
/// file name extension (`pdf`, `.tar.gz`), a MIME type (`image/png`), a MIME
/// category (`image`, `audio`, `video`, `text`, …), `file` or `folder`.
/// Words of the form `size>=N`, `size<=N`, `size>N` or `size<N` keep files
/// within that size and drop folders. `content:WORD` or `content:"a phrase"`
/// keeps plain text files containing it, ignoring case; only these words read
/// files. All filters must match. The remaining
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
    /// Phrases that file contents must all contain.
    contents: Vec<ContentPhrase>,
}

impl SearchQuery {
    /// Parses `term`, or returns `None` if it searches for nothing.
    pub fn parse(term: &str) -> Option<Self> {
        let mut types = Vec::new();
        let mut min_size: Option<u64> = None;
        let mut max_size_exclusive: Option<u64> = None;
        let mut contents = Vec::new();
        let mut name_words = Vec::new();
        let mut has_filter = false;

        for word in split_words(term) {
            let lower = word.to_ascii_lowercase();
            if lower.starts_with("content:") {
                let value = &word["content:".len()..];
                let phrase = match value.strip_prefix('"') {
                    Some(quoted) => quoted.strip_suffix('"').unwrap_or(quoted),
                    None => value,
                };
                if !phrase.is_empty() {
                    contents.push(ContentPhrase::new(phrase)?);
                    has_filter = true;
                    continue;
                }
            } else if let Some(values) = lower.strip_prefix("type:") {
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
            contents,
        })
    }

    /// Whether the search reads file contents.
    pub fn searches_contents(&self) -> bool {
        !self.contents.is_empty()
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

    /// Whether an entry with a matching name passes all filters, reading the
    /// file if the search has content phrases. Only regular files are read.
    fn matches_entry(
        &self,
        path: &Path,
        name: &str,
        metadata: &fs::Metadata,
        cancelled: &AtomicBool,
    ) -> bool {
        if !self.matches_filters(name, metadata.is_dir(), metadata.len()) {
            return false;
        }
        if self.contents.is_empty() {
            return true;
        }
        if !metadata.is_file() {
            return false;
        }
        match file_contains(path, &self.contents, cancelled) {
            Ok(found) => found,
            Err(err) => {
                log::debug!("failed to search contents of {}: {}", path.display(), err);
                false
            }
        }
    }
}

/// Searches `search_location` for `term`, passing each result to `callback`
/// until it returns `false`. Setting `cancelled` stops the search promptly,
/// also while a file's contents are read.
pub fn scan_search<F: Fn(SearchItem) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    cancelled: &AtomicBool,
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
                        if cancelled.load(Ordering::Relaxed) {
                            return ignore::WalkState::Quit;
                        }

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

                            if query.matches_entry(path, file_name, &metadata, cancelled)
                                && !cancelled.load(Ordering::Relaxed)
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
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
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
                                    if query.matches_entry(&path, &file_name, &metadata, cancelled)
                                        && !cancelled.load(Ordering::Relaxed)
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
            // Trashed files are not read; a content search finds nothing there.
            if !query.searches_contents() {
                Trash::scan_search(callback, &query);
            }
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
            &AtomicBool::new(false),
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

    /// A disposable tree where the searched phrase is only in some contents.
    fn content_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |name: &str, contents: &[u8]| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        put("notes.txt", b"Agenda:\nthe QUARTERLY Budget review\n");
        put("deep/minutes.md", "café quarterly budget ✓".as_bytes());
        put("quarterly budget.txt", b"nothing relevant");
        put("other.txt", b"quarterly report, budget later");
        put("image.bin", b"quarterly budget\0\x89PNG");
        put(".hidden/secret.txt", b"quarterly budget");
        // The phrase is split across two chunks.
        let mut split = vec![b'x'; CONTENT_CHUNK - 7];
        split.extend_from_slice(b"quarterly budget");
        put("split.log", &split);
        fs::create_dir_all(root.join("quarterly budget")).unwrap();
        // Reading a FIFO would wait for a writer forever.
        let fifo =
            std::ffi::CString::new(root.join("pipe.txt").into_os_string().into_encoded_bytes())
                .unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        dir
    }

    #[test]
    fn content_phrase_finds_files_by_contents_only() {
        let dir = content_tree();
        let root = dir.path();

        assert_eq!(
            search(root, "content:\"Quarterly budget\""),
            ["deep/minutes.md", "notes.txt", "split.log"]
        );
        // A word, combined with a name and type filter, and several phrases.
        assert_eq!(search(root, "content:budget type:md"), ["deep/minutes.md"]);
        assert_eq!(search(root, "min content:café"), ["deep/minutes.md"]);
        assert_eq!(
            search(root, "content:report content:QUARTERLY"),
            ["other.txt"]
        );
        // Without `content:` contents are not read; a quote may be left open.
        assert_eq!(
            search(root, "quarterly budget"),
            ["quarterly budget", "quarterly budget.txt"]
        );
        assert_eq!(search(root, "notes content:\"budget review"), ["notes.txt"]);
        assert!(search(root, "content:\"absent phrase\"").is_empty());
        // An empty phrase is part of the name.
        assert!(search(root, "content:").is_empty());
    }

    #[test]
    fn splits_quoted_content_phrases() {
        assert_eq!(
            split_words("  a  CONTENT:\"two  words\" type:txt content:x "),
            ["a", "CONTENT:\"two  words\"", "type:txt", "content:x"]
        );
        assert_eq!(split_words("content:\"open end"), ["content:\"open end"]);
        assert!(split_words("   ").is_empty());
    }

    #[test]
    fn cancellation_stops_a_content_search() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        const FILES: usize = 500;
        for i in 0..FILES {
            fs::write(root.join(format!("{i}.txt")), b"the quarterly budget").unwrap();
        }

        // Cancelled from the first result on, while the callback keeps asking
        // for more: at most one result per walker thread (12 at most) arrives.
        let cancelled = AtomicBool::new(false);
        let found = std::sync::atomic::AtomicUsize::new(0);
        scan_search(
            &SearchLocation::Path(root.to_path_buf()),
            "content:\"quarterly budget\"",
            false,
            &cancelled,
            |_| {
                found.fetch_add(1, Ordering::SeqCst);
                cancelled.store(true, Ordering::SeqCst);
                true
            },
        );
        let found = found.into_inner();
        assert!(
            (1..=12).contains(&found),
            "{found} results after cancelling"
        );

        // A search cancelled before it starts finds nothing, and reading a
        // matching file stops.
        let found = std::sync::atomic::AtomicUsize::new(0);
        scan_search(
            &SearchLocation::Path(root.to_path_buf()),
            "content:budget",
            false,
            &cancelled,
            |_| {
                found.fetch_add(1, Ordering::SeqCst);
                true
            },
        );
        assert_eq!(found.into_inner(), 0);
        let phrases = [ContentPhrase::new("budget").unwrap()];
        let path = root.join("0.txt");
        assert!(file_contains(&path, &phrases, &AtomicBool::new(false)).unwrap());
        assert!(!file_contains(&path, &phrases, &cancelled).unwrap());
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
