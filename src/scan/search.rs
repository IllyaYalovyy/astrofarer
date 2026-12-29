use jiff::Zoned;
use regex::Regex;
use rustc_hash::FxHashMap;
use rustix::process::{Pid, Signal, kill_process};
use std::borrow::Cow;
use std::fs;
use std::io::{self, Read};
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::item::{FsKind, SearchItem};
use crate::location::SearchLocation;
use crate::scan::document::{self, DocumentKind};
use crate::scan::filter::{TimeRange, kind_extensions, split_words, unquote};
use crate::scan::local_search::{self, IndexedContent};
use crate::scan::matching_line::{BYTES_AFTER, BYTES_BEFORE, MatchingLine};
use crate::scan::search_feed::MAX_SEARCH_RESULTS;
use crate::scan::tree_index::{IndexedFolder, POLL, TreeIndex};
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
    /// Any of the extensions of a kind of files, such as `document`.
    Kind(&'static [&'static str]),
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
            kind if let Some(extensions) = kind_extensions(kind) => Self::Kind(extensions),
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
            Self::Extension(extension) => has_extension(name, extension),
            Self::Kind(extensions) => extensions
                .iter()
                .any(|extension| has_extension(name, extension)),
        }
    }
}

/// Whether `name` ends with a dot and the lowercase `extension`, and is more than that.
fn has_extension(name: &str, extension: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.strip_suffix(extension)
        .and_then(|stem| stem.strip_suffix('.'))
        .is_some_and(|stem| !stem.is_empty())
}

/// Parses `type:pdf,image` or a kind such as `audio:`, which may be followed by a name.
fn parse_types(word: &str) -> Option<(Vec<TypeFilter>, &str)> {
    let (filter, value) = word.split_once(':')?;
    let filter = filter.to_ascii_lowercase();
    if filter == "type" {
        let types = value
            .split(',')
            .map(TypeFilter::parse)
            .collect::<Option<_>>()?;
        return Some((types, ""));
    }
    let is_kind = matches!(filter.as_str(), "audio" | "video" | "image")
        || kind_extensions(&filter).is_some();
    is_kind.then(|| (TypeFilter::parse(&filter).into_iter().collect(), value))
}

/// Parses `in:FOLDER` into the lowercase name of the folder.
fn parse_folder(word: &str) -> Option<String> {
    let (filter, folder) = word.split_once(':')?;
    let folder = unquote(folder).trim_end_matches('/');
    (filter.eq_ignore_ascii_case("in") && !folder.is_empty()).then(|| folder.to_lowercase())
}

/// Takes the first of `words`, with those after it that belong to the same filter: in
/// `content: word` or `size > 5MB` spaces are around the value.
fn take_spaced_filter<'a>(words: &mut &[&'a str], now: &Zoned) -> Cow<'a, str> {
    const FILTERS: [&str; 8] = [
        "content", "type", "in", "name", "regex", "size", "modified", "created",
    ];
    const SIGNS: [char; 4] = [':', '<', '>', '='];
    let is_filter = |word: &str| SearchQuery::default().add_filter(word, now);

    let first = words[0];
    let plain = first.strip_prefix('-').unwrap_or(first);
    let filter = plain.trim_end_matches(SIGNS).to_ascii_lowercase();
    if FILTERS.contains(&filter.as_str()) {
        let mut joined = plain.to_string();
        for (position, word) in words.iter().enumerate().skip(1) {
            let continues = joined.ends_with(SIGNS) || word.starts_with(['<', '>']);
            // `content: type:pdf` has no text to look for yet
            if !continues || word.starts_with('-') || is_filter(word) {
                break;
            }
            joined.push_str(word);
            if is_filter(&joined) {
                *words = &words[position + 1..];
                let sign = &first[..first.len() - plain.len()];
                return Cow::Owned(format!("{sign}{joined}"));
            }
        }
    }
    *words = &words[1..];
    Cow::Borrowed(first)
}

/// Parses `name:PATTERN`, where `*` stands for any text and `?` for any character of the
/// whole name, or `regex:PATTERN`, which finds a regular expression in the name.
fn parse_name_pattern(word: &str) -> Option<Regex> {
    let (filter, value) = word.split_once(':')?;
    let value = unquote(value);
    if value.is_empty() {
        return None;
    }
    let pattern = match filter.to_ascii_lowercase().as_str() {
        "regex" => value.to_string(),
        "name" => {
            let pattern = regex::escape(value)
                .replace(r"\*", ".*")
                .replace(r"\?", ".");
            format!("(?s)^{pattern}$")
        }
        _ => return None,
    };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .inspect_err(|err| log::debug!("failed to parse {word:?}: {err}"))
        .ok()
}

/// Finds `text` in a name, ignoring case.
fn name_regex(text: &str) -> Option<Regex> {
    regex::RegexBuilder::new(&regex::escape(text))
        .case_insensitive(true)
        .build()
        .inspect_err(|err| log::warn!("failed to search for {text:?}: {err}"))
        .ok()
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

/// The most space that may separate two words of a phrase, as where a line ends.
const MAX_SPACE: usize = 32;

/// Letters that documents also store as one character.
const LIGATURES: [(&str, &str); 5] = [
    ("ffi", "(?:ffi|\u{fb03}|\u{fb00}i|f\u{fb01})"),
    ("ffl", "(?:ffl|\u{fb04}|\u{fb00}l|f\u{fb02})"),
    ("ff", "(?:ff|\u{fb00})"),
    ("fi", "(?:fi|\u{fb01})"),
    ("fl", "(?:fl|\u{fb02})"),
];

/// A pattern for `phrase` as documents may write it: broken into lines anywhere between
/// words, with ligatures and with typographic apostrophes.
fn phrase_pattern(phrase: &str) -> String {
    let mut pattern = String::new();
    let mut rest = phrase;
    while let Some(first) = rest.chars().next() {
        let ligature = LIGATURES.iter().find(|(letters, _)| {
            rest.get(..letters.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(letters))
        });
        if let Some((letters, written)) = ligature {
            pattern.push_str(written);
            rest = &rest[letters.len()..];
        } else if first.is_whitespace() {
            pattern.push_str(&format!(r"\s{{1,{MAX_SPACE}}}"));
            rest = rest.trim_start();
        } else {
            match first {
                '\'' | '\u{2019}' => pattern.push_str("['\u{2019}]"),
                _ => pattern.push_str(&regex::escape(first.encode_utf8(&mut [0; 4]))),
            }
            rest = &rest[first.len_utf8()..];
        }
    }
    pattern
}

/// A phrase searched in file contents, matched case-insensitively.
#[derive(Clone, Debug)]
struct ContentPhrase {
    /// The phrase as typed.
    text: String,
    regex: regex::bytes::Regex,
    /// Longest match in bytes; a UTF-8 character has at most 4.
    max_len: usize,
}

impl ContentPhrase {
    fn new(phrase: &str) -> Option<Self> {
        let pattern = phrase_pattern(phrase);
        match regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(true)
            .build()
        {
            Ok(regex) => Some(Self {
                text: phrase.to_string(),
                regex,
                max_len: phrase
                    .chars()
                    .map(|c| if c.is_whitespace() { MAX_SPACE * 4 } else { 4 })
                    .sum(),
            }),
            Err(err) => {
                log::warn!("failed to parse regex {pattern:?}: {err}");
                None
            }
        }
    }
}

/// Program that extracts the text of a PDF, from poppler-utils.
pub const PDF_EXTRACTOR: &str = "pdftotext";

/// How a PDF file starts.
const PDF_MAGIC: &[u8] = b"%PDF-";

/// How often a running PDF extraction checks whether the search was cancelled.
const EXTRACTION_POLL: Duration = Duration::from_millis(20);

/// Finds the executable `name` in the `PATH` folders.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|path| {
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

/// What reading file contents needs besides the phrases, shared by the walker
/// threads of one search.
struct ContentReader<'a> {
    cancelled: &'a AtomicBool,
    /// The PDF text extractor, if installed.
    pdf_extractor: Option<PathBuf>,
    /// Set once a PDF was skipped because no extractor is installed.
    pdf_skipped: AtomicBool,
    /// LocalSearch's matches, taken instead of reading those files.
    indexed: OnceLock<IndexedContent>,
    /// Files read before the index answered that may still match its text, at most
    /// [`MAX_PENDING`].
    pending: Mutex<Vec<PendingContent>>,
    /// Signalled when the index answered.
    answered: Condvar,
    /// Number of files matched from `indexed`.
    indexed_answers: AtomicUsize,
}

/// A file whose direct read missed while the index was still working.
struct PendingContent {
    path: PathBuf,
    pdf_skipped: bool,
}

/// Files remembered for the answer of the index, which take a few megabytes. Reading more
/// waits for the answer.
const MAX_PENDING: usize = 50_000;

impl<'a> ContentReader<'a> {
    fn new(cancelled: &'a AtomicBool, pdf_extractor: Option<PathBuf>) -> Self {
        Self {
            cancelled,
            pdf_extractor,
            pdf_skipped: AtomicBool::new(false),
            indexed: OnceLock::new(),
            pending: Mutex::new(Vec::new()),
            answered: Condvar::new(),
            indexed_answers: Default::default(),
        }
    }

    /// What makes the regular file at `path` match: the index or its own text.
    fn entry_contains(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
        phrases: &[&ContentPhrase],
    ) -> Option<ContentMatch> {
        #[cfg(test)]
        throttle::wait(path, self.cancelled);
        // The index cannot rule a file out: its extracted text may omit markup.
        if self
            .indexed
            .get()
            .is_some_and(|index| index.contains(path, metadata))
        {
            self.indexed_answers.fetch_add(1, Ordering::Relaxed);
            return Some(ContentMatch::default());
        }
        let pdf_skipped = match self.file_contains(path, phrases) {
            Ok(Answer::Found(found)) => return Some(found),
            Ok(Answer::Missing) => false,
            Ok(Answer::NoExtractor) => true,
            Err(err) => {
                log::debug!("failed to search contents of {}: {}", path.display(), err);
                false
            }
        };
        // Synchronize with the index publishing its answer and draining misses.
        let mut pending = self.pending.lock().unwrap();
        while pending.len() >= MAX_PENDING
            && self.indexed.get().is_none()
            && !self.cancelled.load(Ordering::Relaxed)
        {
            pending = self.answered.wait_timeout(pending, POLL).unwrap().0;
        }
        if let Some(index) = self.indexed.get() {
            if index.contains(path, metadata) {
                return Some(ContentMatch::default());
            }
            if pdf_skipped {
                self.pdf_skipped.store(true, Ordering::Relaxed);
            }
        } else {
            pending.push(PendingContent {
                path: path.to_path_buf(),
                pdf_skipped,
            });
        }
        None
    }

    /// Publishes the index for future reads and revisits earlier misses.
    fn apply_index(
        &self,
        indexed: IndexedContent,
        callback: &impl Fn(SearchItem, Option<MatchingLine>) -> bool,
    ) {
        self.indexed.set(indexed).unwrap();
        let pending = std::mem::take(&mut *self.pending.lock().unwrap());
        self.answered.notify_all();
        let indexed = self.indexed.get().unwrap();
        for entry in pending {
            if self.cancelled.load(Ordering::Relaxed) {
                break;
            }
            let PendingContent { path, .. } = &entry;
            if indexed.knows(path)
                && let Ok(metadata) = fs::symlink_metadata(path)
                && indexed.contains(path, &metadata)
                && let Some(name) = path.file_name()
            {
                let name = name.to_string_lossy().into_owned();
                if !callback(SearchItem::Path(entry.path, name, metadata), None) {
                    break;
                }
            } else if entry.pdf_skipped {
                self.pdf_skipped.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Whether the regular file at `path` contains every phrase. A PDF is
    /// searched in the text its extractor prints; any other file only if it is
    /// plain text or a document.
    fn file_contains(&self, path: &Path, phrases: &[&ContentPhrase]) -> io::Result<Answer> {
        let mut file = fs::File::open(path)?;
        let mut head = Vec::with_capacity(PDF_MAGIC.len());
        file.by_ref()
            .take(PDF_MAGIC.len() as u64)
            .read_to_end(&mut head)?;
        if head == PDF_MAGIC {
            drop(file);
            return match &self.pdf_extractor {
                Some(extractor) => self.pdf_contains(path, phrases, extractor),
                None => Ok(Answer::NoExtractor),
            };
        }
        let kind = DocumentKind::of(path, &head);
        if let Some(kind) = kind {
            let mut finder = Finder::new(phrases);
            let text = fs::File::open(path)?;
            let read = document::search_text(text, kind, self.cancelled, |part| {
                finder.read(part, self.cancelled, false)
            });
            if matches!(kind, DocumentKind::Zip(_)) || matches!(read, Ok(true)) {
                return read.map(|_| finder.answer());
            }
        }
        // Those who write markup search for it too
        let mut finder = Finder::new(phrases);
        finder.read(io::Cursor::new(head).chain(file), self.cancelled, true)?;
        Ok(finder.answer())
    }

    /// Whether the text of the PDF at `path` contains every phrase. The extractor is
    /// stopped as soon as the answer is known or the search is cancelled.
    fn pdf_contains(
        &self,
        path: &Path,
        phrases: &[&ContentPhrase],
        extractor: &Path,
    ) -> io::Result<Answer> {
        // A relative path starting with `-` would be read as an option.
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            Path::new(".").join(path)
        };
        let mut child = Command::new(extractor)
            .args(["-q", "-enc", "UTF-8"])
            .arg(&path)
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("extractor output is not piped"));
        };
        let pid = child.id();
        let found = thread::scope(|scope| {
            // Reading blocks while the extractor works on a page, so cancelling
            // is watched apart. The child is not waited for yet: its pid is
            // still its own.
            let (done_tx, done_rx) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    done_rx.recv_timeout(EXTRACTION_POLL)
                {
                    if self.cancelled.load(Ordering::Relaxed) {
                        if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                            let _ = kill_process(pid, Signal::KILL);
                        }
                        break;
                    }
                }
            });
            let mut finder = Finder::new(phrases);
            let found = finder
                .read(stdout, self.cancelled, false)
                .map(|_| finder.answer());
            drop(done_tx);
            found
        });
        // Stop the extractor if the answer came before its end.
        let _ = child.kill();
        let status = child.wait()?;
        let found = found?;
        if found == Answer::Missing && !status.success() && !self.cancelled.load(Ordering::Relaxed)
        {
            log::debug!(
                "{} failed for {}: {}",
                extractor.display(),
                path.display(),
                status
            );
        }
        Ok(found)
    }
}

/// What a search found in the contents of an entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ContentMatch {
    /// The line with the first phrase found, unless the contents were not read here.
    line: Option<MatchingLine>,
}

/// The answer of reading a file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Found(ContentMatch),
    /// Also once the search is cancelled.
    Missing,
    /// It is a PDF, and no extractor is installed.
    NoExtractor,
}

/// The phrases found so far in the parts of a file.
struct Finder<'a> {
    phrases: &'a [&'a ContentPhrase],
    found: Vec<bool>,
    line: Option<MatchingLine>,
}

impl<'a> Finder<'a> {
    fn new(phrases: &'a [&'a ContentPhrase]) -> Self {
        Self {
            phrases,
            found: vec![false; phrases.len()],
            line: None,
        }
    }

    fn found_all(&self) -> bool {
        self.found.iter().all(|found| *found)
    }

    fn answer(self) -> Answer {
        if self.found_all() {
            Answer::Found(ContentMatch { line: self.line })
        } else {
            Answer::Missing
        }
    }

    /// Reads one part until every phrase was found, and returns whether that is so. It is
    /// read in chunks, so its size does not matter. With `text_only`, reading stops at the
    /// first chunk holding a NUL byte, which marks binary data. Setting `cancelled` stops
    /// it too.
    fn read(
        &mut self,
        mut reader: impl Read,
        cancelled: &AtomicBool,
        text_only: bool,
    ) -> io::Result<bool> {
        // Keep enough of the previous chunk to find a phrase split across chunks and to
        // show what is before it.
        let overlap = self
            .phrases
            .iter()
            .map(|phrase| phrase.max_len)
            .max()
            .unwrap_or(0)
            .max(BYTES_BEFORE);
        let mut buf = Vec::with_capacity(CONTENT_CHUNK + overlap);
        // Where the phrase to show is, until the rest of its line was read
        let mut to_show: Option<Range<usize>> = None;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let kept = buf.len();
            buf.resize(kept + CONTENT_CHUNK, 0);
            let read = match reader.read(&mut buf[kept..]) {
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                    buf.truncate(kept);
                    continue;
                }
                Err(err) => return Err(err),
            };
            buf.truncate(kept + read);
            let ended = read == 0 || (text_only && buf[kept..].contains(&0));
            if ended {
                buf.truncate(kept);
            } else {
                for (phrase, found) in self.phrases.iter().zip(&mut self.found) {
                    if !*found && let Some(place) = phrase.regex.find(&buf) {
                        *found = true;
                        if self.line.is_none() && to_show.is_none() {
                            to_show = Some(place.range());
                        }
                    }
                }
            }
            if let Some(place) = to_show.take_if(|place| {
                let rest = &buf[place.end..];
                ended || rest.len() >= BYTES_AFTER || rest.contains(&b'\n')
            }) {
                self.line = Some(MatchingLine::new(&buf, place));
            }
            if ended || (to_show.is_none() && self.found_all()) {
                return Ok(self.found_all());
            }
            if to_show.is_none() {
                buf.drain(..buf.len().saturating_sub(overlap));
            }
        }
    }
}

/// What the filters of a search judge an entry by.
#[derive(Clone, Copy, Debug)]
pub struct EntryFacts<'a> {
    pub name: &'a str,
    pub is_dir: bool,
    /// In bytes; ignored for folders.
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

impl<'a> EntryFacts<'a> {
    fn new(name: &'a str, metadata: &fs::Metadata) -> Self {
        Self {
            name,
            is_dir: metadata.is_dir(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
        }
    }
}

/// The shortest word searched in contents too, in bytes; a shorter one is in most files.
const MIN_CONTENT_WORD: usize = 3;
/// The largest file read for a search that does not ask for contents, in bytes.
const MAX_IMPLICIT_READ: u64 = 64 << 20;

/// A plain word of a search.
#[derive(Clone, Debug)]
struct Word {
    in_name: Regex,
    in_contents: ContentPhrase,
}

/// A filename search with optional filters, parsed from the search term.
///
/// Plain words must all be part of the name, in any order and ignoring case;
/// `"two words"` in quotes are one. The other words are filters, which must
/// all match:
///
/// - `type:VALUE[,VALUE…]` keeps results of any listed type: a file name
///   extension (`pdf`, `.tar.gz`), a MIME type (`image/png`), a MIME category
///   (`image`, `audio`, `video`, `text`, …), `document`, `archive`, `code`,
///   `file` or `folder`. `audio:`, `video:`, `image:`, `document:`, `archive:`
///   and `code:` are short for these, and may be followed by a name.
/// - `size>=N`, `size<=N`, `size>N` or `size<N` keep files within that size
///   and drop folders.
/// - `modified` and `created` are followed by a [`TimeRange`].
/// - `in:FOLDER` keeps what is anywhere below a folder of that name.
/// - `name:PATTERN` compares the whole name, with `*` for any text and `?` for
///   any character; `regex:PATTERN` finds a regular expression in the name.
///   Both ignore case, and may be quoted.
/// - `content:WORD` or `content:"a phrase"` keeps plain text files, PDFs and
///   the documents of [`DocumentKind`] containing it, ignoring case; only these words read files, and PDFs only
///   with [`PDF_EXTRACTOR`] installed.
///
/// Spaces may be around the value of a filter, as in `content: word` or `size > 5MB`.
///
/// A search without `content:` can go on in the contents of the other files, see
/// [`Self::for_contents`].
///
/// `-` before a plain word, `type:`, a kind, `in:`, `name:` or `regex:` drops what matches it.
/// Words that are not valid filters are part of the name.
#[derive(Clone, Debug, Default)]
pub struct SearchQuery {
    /// Plain words, which the name must all contain.
    words: Vec<Word>,
    /// Look for the words missing in the name in the contents, and pass over the entries
    /// that have them all in the name.
    words_in_contents: bool,
    /// Patterns the name must all match.
    names: Vec<Regex>,
    /// Texts the name must not contain.
    excluded_names: Vec<Regex>,
    types: Vec<TypeFilter>,
    excluded_types: Vec<TypeFilter>,
    /// Smallest size kept, in bytes.
    min_size: Option<u64>,
    /// Size from which files are dropped, in bytes.
    max_size_exclusive: Option<u64>,
    modified: Option<TimeRange>,
    created: Option<TimeRange>,
    /// Lowercase names of folders that results must be below.
    folders: Vec<String>,
    /// Lowercase names of folders left out with all below them.
    excluded_folders: Vec<String>,
    /// Phrases that file contents must all contain.
    contents: Vec<ContentPhrase>,
}

impl SearchQuery {
    /// Parses `term`, or returns `None` if it searches for nothing.
    pub fn parse(term: &str) -> Option<Self> {
        Self::parse_at(term, &Zoned::now())
    }

    /// [`Self::parse`] with ages counted back from `now`.
    fn parse_at(term: &str, now: &Zoned) -> Option<Self> {
        let words = split_words(term);
        if words.is_empty() {
            return None;
        }
        let mut query = Self::default();
        let mut words = words.as_slice();
        while !words.is_empty() {
            let word = take_spaced_filter(&mut words, now);
            let word = word.as_ref();
            let excluded = word.strip_prefix('-').filter(|word| !word.is_empty());
            let parsed = match excluded {
                Some(word) => query.exclude(word),
                None => query.add_filter(word, now) || query.add_name(word),
            };
            if !parsed {
                return None;
            }
        }
        Some(query)
    }

    /// Adds the filter `word`. Returns `false` if it is none.
    fn add_filter(&mut self, word: &str, now: &Zoned) -> bool {
        let lower = word.to_ascii_lowercase();
        if let Some((types, name)) = parse_types(word) {
            self.types.extend(types);
            return name.is_empty() || self.add_name(name);
        }
        if lower.starts_with("content:") {
            let phrase = unquote(&word["content:".len()..]);
            let phrase = Some(phrase).filter(|phrase| !phrase.is_empty());
            let Some(phrase) = phrase.and_then(ContentPhrase::new) else {
                return false;
            };
            self.contents.push(phrase);
            return true;
        }
        if let Some(folder) = parse_folder(word) {
            self.folders.push(folder);
            return true;
        }
        if let Some(pattern) = parse_name_pattern(word) {
            self.names.push(pattern);
            return true;
        }
        for (filter, range) in [
            ("modified", &mut self.modified),
            ("created", &mut self.created),
        ] {
            if let Some(bound) = lower.strip_prefix(filter)
                && let Some(bound) = TimeRange::parse(bound, now)
            {
                *range = Some(range.map_or(bound, |range| range.and(bound)));
                return true;
            }
        }
        lower
            .strip_prefix("size")
            .is_some_and(|bound| self.add_size(bound))
    }

    fn add_size(&mut self, bound: &str) -> bool {
        let (min, max) = if let Some(value) = bound.strip_prefix(">=") {
            (parse_size(value), None)
        } else if let Some(value) = bound.strip_prefix("<=") {
            (None, parse_size(value).map(|size| size.saturating_add(1)))
        } else if let Some(value) = bound.strip_prefix('>') {
            (parse_size(value).map(|size| size.saturating_add(1)), None)
        } else if let Some(value) = bound.strip_prefix('<') {
            (None, parse_size(value))
        } else {
            (None, None)
        };
        self.min_size = self.min_size.max(min);
        if let Some(max) = max {
            self.max_size_exclusive = Some(self.max_size_exclusive.map_or(max, |old| old.min(max)));
        }
        min.is_some() || max.is_some()
    }

    fn add_name(&mut self, word: &str) -> bool {
        let text = unquote(word);
        let word = name_regex(text).zip(ContentPhrase::new(text));
        let is_valid = word.is_some();
        self.words.extend(word.map(|(in_name, in_contents)| Word {
            in_name,
            in_contents,
        }));
        is_valid
    }

    /// Drops what `word` matches.
    fn exclude(&mut self, word: &str) -> bool {
        if let Some((types, "")) = parse_types(word) {
            self.excluded_types.extend(types);
        } else if let Some(folder) = parse_folder(word) {
            self.excluded_folders.push(folder);
        } else if let Some(pattern) = parse_name_pattern(word) {
            self.excluded_names.push(pattern);
        } else {
            let name = unquote(word);
            // An empty text, as in a quote just opened, is part of every name
            if !name.is_empty() {
                let Some(name) = name_regex(name) else {
                    return false;
                };
                self.excluded_names.push(name);
            }
        }
        true
    }

    /// The search for the entries that this one passes over as their names lack some of the
    /// plain words, while their contents have those. `None` if contents are searched
    /// already or a word is too short.
    pub fn for_contents(&self) -> Option<Self> {
        let is_long = |word: &Word| word.in_contents.text.len() >= MIN_CONTENT_WORD;
        (!self.searches_contents() && !self.words.is_empty() && self.words.iter().all(is_long))
            .then(|| Self {
                words_in_contents: true,
                ..self.clone()
            })
    }

    /// Whether the search reads file contents.
    pub fn searches_contents(&self) -> bool {
        self.words_in_contents || !self.contents.is_empty()
    }

    /// The phrases that contents may have to contain.
    fn content_phrases(&self) -> Vec<&ContentPhrase> {
        if self.words_in_contents {
            self.words.iter().map(|word| &word.in_contents).collect()
        } else {
            self.contents.iter().collect()
        }
    }

    /// Whether the name, type and size of an entry tell if it is a result.
    pub fn needs_only_basic_facts(&self) -> bool {
        self.contents.is_empty()
            && self.modified.is_none()
            && self.created.is_none()
            && self.folders.is_empty()
            && self.excluded_folders.is_empty()
    }

    /// Whether the name part of the search matches `name`.
    pub fn matches_name(&self, name: &str) -> bool {
        self.names.iter().all(|regex| regex.is_match(name))
            && self.words.iter().all(|word| word.in_name.is_match(name)) != self.words_in_contents
            && !self.excluded_names.iter().any(|regex| regex.is_match(name))
    }

    /// Whether the entries of `folder` can be results of a search in `root`.
    pub fn matches_folder(&self, root: &Path, folder: &Path) -> bool {
        self.folders.is_empty() && self.excluded_folders.is_empty() || {
            let above: Vec<_> = folder
                .strip_prefix(root)
                .unwrap_or(folder)
                .iter()
                .map(|name| name.to_string_lossy().to_lowercase())
                .collect();
            self.folders.iter().all(|folder| above.contains(folder))
                && !self
                    .excluded_folders
                    .iter()
                    .any(|folder| above.contains(folder))
        }
    }

    /// Whether `folder` or one above it, up to `root`, is excluded.
    fn excludes_folder(&self, root: &Path, folder: &Path) -> bool {
        !self.excluded_folders.is_empty()
            && folder
                .strip_prefix(root)
                .unwrap_or(folder)
                .iter()
                .any(|name| {
                    let name = name.to_string_lossy().to_lowercase();
                    self.excluded_folders.contains(&name)
                })
    }

    /// Whether an entry with a matching name in a matching folder passes the
    /// other filters, except for contents.
    pub fn matches_filters(&self, entry: &EntryFacts<'_>) -> bool {
        self.matches_all_but_creation(entry)
            && self
                .created
                .is_none_or(|created| entry.created.is_some_and(|time| created.contains(time)))
    }

    /// Whether only the missing creation time keeps an entry from passing.
    fn lacks_creation_time(&self, entry: &EntryFacts<'_>) -> bool {
        self.created.is_some() && entry.created.is_none() && self.matches_all_but_creation(entry)
    }

    fn matches_all_but_creation(&self, entry: &EntryFacts<'_>) -> bool {
        let &EntryFacts {
            name,
            is_dir,
            size,
            modified,
            ..
        } = entry;
        let is_type = |filter: &TypeFilter| filter.matches(name, is_dir);
        if !self.types.is_empty() && !self.types.iter().any(is_type)
            || self.excluded_types.iter().any(is_type)
            || is_dir && self.excluded_folders.contains(&name.to_lowercase())
        {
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
        self.modified
            .is_none_or(|range| modified.is_some_and(|time| range.contains(time)))
    }

    /// [`Self::matches_filters`], noting in `progress` if a creation time was needed but is
    /// not known.
    fn passes(&self, entry: &EntryFacts<'_>, progress: &SearchProgress) -> bool {
        if self.lacks_creation_time(entry) {
            progress
                .creation_time_missing
                .store(true, Ordering::Relaxed);
        }
        self.matches_filters(entry)
    }

    /// What makes an entry with a matching name a result, if it passes all filters. The
    /// file is read if the search has content phrases. Only regular files are read.
    fn matches_entry(
        &self,
        path: &Path,
        name: &str,
        metadata: &fs::Metadata,
        reader: &ContentReader<'_>,
        progress: &SearchProgress,
    ) -> Option<ContentMatch> {
        if !self.passes(&EntryFacts::new(name, metadata), progress) {
            return None;
        }
        if !self.searches_contents() {
            return Some(ContentMatch::default());
        }
        if !metadata.is_file() {
            return None;
        }
        let mut phrases = self.content_phrases();
        if self.words_in_contents {
            if metadata.len() > MAX_IMPLICIT_READ {
                return None;
            }
            if FsKind::new(metadata) != FsKind::Local {
                progress.remote_contents.store(true, Ordering::Relaxed);
                return None;
            }
            phrases = self
                .words
                .iter()
                .filter(|word| !word.in_name.is_match(name))
                .map(|word| &word.in_contents)
                .collect();
        }
        progress.read.fetch_add(1, Ordering::Relaxed);
        reader.entry_contains(path, metadata, &phrases)
    }
}

/// Holds content searches inside chosen folders, so that a test can stop one
/// while it is at work on little data.
#[cfg(test)]
pub(crate) mod throttle {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    #[derive(Clone)]
    struct Held {
        dir: PathBuf,
        /// Files let through before the rest wait.
        allowed: u64,
        passed: Arc<AtomicU64>,
    }

    static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

    /// Holds searches reading inside a folder, until dropped.
    pub(crate) struct SearchHold(Held);

    impl SearchHold {
        /// Lets searches read `allowed` files inside `dir`; reading another
        /// waits until its search is cancelled. However fast the machine is,
        /// the search is still at work when the test looks.
        pub(crate) fn after(dir: &Path, allowed: u64) -> Self {
            let held = Held {
                dir: dir.to_path_buf(),
                allowed,
                passed: Arc::default(),
            };
            lock().push(held.clone());
            Self(held)
        }
    }

    impl Drop for SearchHold {
        fn drop(&mut self) {
            lock().retain(|held| held.dir != self.0.dir);
        }
    }

    fn lock() -> std::sync::MutexGuard<'static, Vec<Held>> {
        HELD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn wait(path: &Path, cancelled: &AtomicBool) {
        let Some(held) = lock()
            .iter()
            .find(|held| path.starts_with(&held.dir))
            .cloned()
        else {
            return;
        };
        if held.passed.fetch_add(1, Ordering::SeqCst) < held.allowed {
            return;
        }
        while !cancelled.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// What a finished search could not do, for the user to know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOutcome {
    /// PDFs were left out of a content search because [`PDF_EXTRACTOR`] is
    /// not installed.
    pub pdf_extractor_missing: bool,
    /// Entries were left out as the drive does not tell when they were created.
    pub creation_time_missing: bool,
    /// Only names were searched, as the files are on a network drive.
    pub remote_contents_left_out: bool,
}

impl SearchOutcome {
    /// The outcome of this search and a later part of it.
    pub fn and(self, later: Self) -> Self {
        Self {
            pdf_extractor_missing: self.pdf_extractor_missing || later.pdf_extractor_missing,
            creation_time_missing: self.creation_time_missing || later.creation_time_missing,
            remote_contents_left_out: self.remote_contents_left_out
                || later.remote_contents_left_out,
        }
    }
}

/// How far a running search got, counted while it runs and read by the
/// operations panel.
#[derive(Debug, Default)]
pub struct SearchProgress {
    /// Files and folders looked at.
    checked: AtomicU64,
    /// Files whose contents were checked, read or answered by the index.
    read: AtomicU64,
    /// An entry was left out as its creation time is not known.
    creation_time_missing: AtomicBool,
    /// Contents were not read, as they are on a network drive.
    remote_contents: AtomicBool,
}

impl SearchProgress {
    /// Files and folders looked at so far.
    pub fn checked(&self) -> u64 {
        self.checked.load(Ordering::Relaxed)
    }

    /// Files whose contents were checked so far.
    pub fn read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn set(&self, checked: u64, read: u64) {
        self.checked.store(checked, Ordering::Relaxed);
        self.read.store(read, Ordering::Relaxed);
    }
}

/// Threads that look at the entries of a [`TreeIndex`], which wait for the disk when
/// details or contents are read.
fn searchers() -> usize {
    thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
}

/// Entries of an earlier search that are looked up again while the folder is listed.
const MAX_LOOKED_UP: usize = MAX_SEARCH_RESULTS;

/// An entry of an earlier search whose name matches.
struct KnownEntry {
    folder: Arc<IndexedFolder>,
    position: usize,
    /// Set by whichever finds it first: looking it up or listing its folder.
    examined: AtomicBool,
}

/// One search of a [`TreeIndex`], shared by its threads.
struct TreeSearch<'a, F> {
    root: &'a Path,
    tree: &'a TreeIndex,
    query: &'a SearchQuery,
    reader: &'a ContentReader<'a>,
    cancelled: &'a AtomicBool,
    progress: &'a SearchProgress,
    callback: &'a F,
    /// Entries to look up first, as listing the folder may take long to reach them.
    known: FxHashMap<PathBuf, KnownEntry>,
    /// The next folder to look at.
    next: AtomicUsize,
    unkept: Mutex<UnkeptFolders>,
    /// Signalled when folders were added to `unkept` or listed.
    unkept_changed: Condvar,
}

/// The folders that the index had no memory for, which each search lists itself.
#[derive(Default)]
struct UnkeptFolders {
    /// The next one named by the index.
    next: usize,
    /// Folders found below those. The last is taken first, which keeps them few.
    found: Vec<PathBuf>,
    /// Folders being listed now.
    listing: usize,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<F: Fn(SearchItem, Option<MatchingLine>) -> bool + Sync> TreeSearch<'_, F> {
    fn run(&self) {
        let known = Mutex::new(self.known.values());
        thread::scope(|scope| {
            for _ in 1..searchers() {
                scope.spawn(|| self.search(&known));
            }
            self.search(&known);
        });
    }

    fn search<'k>(&self, known: &Mutex<impl Iterator<Item = &'k KnownEntry>>) {
        let next_known = || lock(known).next();
        while !self.cancelled.load(Ordering::Relaxed)
            && let Some(entry) = next_known()
        {
            if let Some(item) = entry.folder.entry(entry.position, true)
                && !entry.examined.swap(true, Ordering::Relaxed)
            {
                self.examine(item);
            }
        }
        while let Some(folder) = self
            .tree
            .folder(self.next.fetch_add(1, Ordering::Relaxed), self.cancelled)
        {
            if !self.search_folder(&folder) {
                return;
            }
        }
        self.search_unkept();
    }

    /// Reports the matching entries of `folder`. Returns `false` once cancelled.
    fn search_folder(&self, folder: &IndexedFolder) -> bool {
        // The search for names counted them before
        if !self.query.words_in_contents {
            self.progress
                .checked
                .fetch_add(folder.len() as u64, Ordering::Relaxed);
        }
        if !self.query.matches_folder(self.root, folder.path()) {
            return true;
        }
        for (position, name) in folder.names() {
            if self.cancelled.load(Ordering::Relaxed) {
                return false;
            }
            if self.query.matches_name(&name)
                && let Some(item) = folder.entry(position, false)
                && !item
                    .path()
                    .and_then(|path| self.known.get(path))
                    .is_some_and(|known| known.examined.swap(true, Ordering::Relaxed))
            {
                self.examine(item);
            }
        }
        true
    }

    /// Lists and searches the folders that the index had no memory for.
    fn search_unkept(&self) {
        /// Counts a folder as listed even if that panicked, as the others wait for it.
        struct Listed<'a, 'b, F>(&'a TreeSearch<'b, F>);
        impl<F> Drop for Listed<'_, '_, F> {
            fn drop(&mut self) {
                lock(&self.0.unkept).listing -= 1;
                self.0.unkept_changed.notify_all();
            }
        }
        while let Some(path) = self.next_unkept() {
            let _listed = Listed(self);
            if self.query.excludes_folder(self.root, &path) {
                continue;
            }
            self.tree
                .list(&path, self.cancelled, &mut |part, subfolders| {
                    if !subfolders.is_empty() {
                        lock(&self.unkept).found.extend(subfolders);
                        self.unkept_changed.notify_all();
                    }
                    self.search_folder(&part)
                });
        }
    }

    /// The next folder to list, waiting for those being listed to add theirs.
    fn next_unkept(&self) -> Option<PathBuf> {
        let mut unkept = lock(&self.unkept);
        loop {
            if self.cancelled.load(Ordering::Relaxed) {
                return None;
            }
            let path = unkept.found.pop().or_else(|| {
                let path = self.tree.unkept_folder(unkept.next)?;
                unkept.next += 1;
                Some(path)
            });
            if path.is_some() {
                unkept.listing += 1;
                return path;
            }
            if unkept.listing == 0 {
                return None;
            }
            unkept = self
                .unkept_changed
                .wait_timeout(unkept, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Reports `item`, whose name matches, if it passes the filters.
    fn examine(&self, item: SearchItem) {
        let item = match item {
            #[cfg(feature = "gvfs")]
            SearchItem::Gvfs(path, info) => {
                let facts = EntryFacts {
                    name: &info.name,
                    is_dir: info.is_dir,
                    size: info.size(),
                    modified: info.modified(),
                    created: info.created(),
                };
                if !self.query.passes(&facts, self.progress) {
                    return;
                }
                if !self.query.searches_contents() {
                    (self.callback)(SearchItem::Gvfs(path, info), None);
                    return;
                }
                match fs::symlink_metadata(&path) {
                    Ok(metadata) => SearchItem::Path(path, info.name, metadata),
                    Err(err) => {
                        log::debug!("failed to read metadata of {}: {err}", path.display());
                        return;
                    }
                }
            }
            item => item,
        };
        if let SearchItem::Path(path, name, metadata) = &item
            && let Some(found) =
                self.query
                    .matches_entry(path, name, metadata, self.reader, self.progress)
            && !self.cancelled.load(Ordering::Relaxed)
        {
            (self.callback)(item, found.line);
        }
    }
}

/// Searches `search_location` for `term`, passing each result to `callback`
/// with the matching line, if its contents were read, until it returns `false`. Setting `cancelled` stops the search promptly,
/// also while a file's contents are read. The names in a folder are taken from
/// `tree`, also while it is still being filled, or else listed for this search.
/// A content search in a folder takes the matches of a running LocalSearch and
/// reads the other files. What was looked at and read is counted in `progress`.
pub fn scan_search<F: Fn(SearchItem, Option<MatchingLine>) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    tree: Option<&TreeIndex>,
    cancelled: &AtomicBool,
    progress: &SearchProgress,
    callback: F,
) -> SearchOutcome {
    scan_search_with(
        search_location,
        term,
        show_hidden,
        tree,
        cancelled,
        progress,
        || find_program(PDF_EXTRACTOR),
        |root, phrases| desktop_index(root, phrases, cancelled),
        callback,
    )
}

/// Continues a finished [`scan_search`] for names with the files that have the words of
/// `term` in their contents, or some of them there and the others in the name. Files on
/// network drives are left out, as each one would be fetched.
pub fn scan_search_contents<F: Fn(SearchItem, Option<MatchingLine>) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    tree: Option<&TreeIndex>,
    cancelled: &AtomicBool,
    progress: &SearchProgress,
    callback: F,
) -> SearchOutcome {
    let Some(query) = SearchQuery::parse(term).and_then(|query| query.for_contents()) else {
        return SearchOutcome::default();
    };
    if let SearchLocation::Path(root) = search_location
        && fs::metadata(root).is_ok_and(|root| FsKind::new(&root) != FsKind::Local)
    {
        return SearchOutcome {
            remote_contents_left_out: true,
            ..SearchOutcome::default()
        };
    }
    scan_query(
        search_location,
        &query,
        show_hidden,
        tree,
        cancelled,
        progress,
        || find_program(PDF_EXTRACTOR),
        |root, phrases| desktop_index(root, phrases, cancelled),
        callback,
    )
}

/// The matches of the desktop's index, if it is to be used.
fn desktop_index(root: &Path, phrases: &[&str], cancelled: &AtomicBool) -> IndexedContent {
    if local_search::uses_desktop_index() {
        local_search::query(None, root, phrases, cancelled)
    } else {
        IndexedContent::default()
    }
}

/// [`scan_search`] with the PDF extractor found by `pdf_extractor` and the
/// matches of `index` for a folder and phrases, both only asked for content
/// searches.
#[allow(
    clippy::too_many_arguments,
    reason = "the arguments of scan_search and two stand-ins"
)]
fn scan_search_with<F: Fn(SearchItem, Option<MatchingLine>) -> bool + Sync>(
    search_location: &SearchLocation,
    term: &str,
    show_hidden: bool,
    tree: Option<&TreeIndex>,
    cancelled: &AtomicBool,
    progress: &SearchProgress,
    pdf_extractor: impl FnOnce() -> Option<PathBuf>,
    index: impl FnOnce(&Path, &[&str]) -> IndexedContent + Send,
    callback: F,
) -> SearchOutcome {
    let Some(query) = SearchQuery::parse(term) else {
        return SearchOutcome::default();
    };
    scan_query(
        search_location,
        &query,
        show_hidden,
        tree,
        cancelled,
        progress,
        pdf_extractor,
        index,
        callback,
    )
}

/// [`scan_search_with`] for a parsed search.
#[allow(clippy::too_many_arguments, reason = "those of scan_search_with")]
fn scan_query<F: Fn(SearchItem, Option<MatchingLine>) -> bool + Sync>(
    search_location: &SearchLocation,
    query: &SearchQuery,
    show_hidden: bool,
    tree: Option<&TreeIndex>,
    cancelled: &AtomicBool,
    progress: &SearchProgress,
    pdf_extractor: impl FnOnce() -> Option<PathBuf>,
    index: impl FnOnce(&Path, &[&str]) -> IndexedContent + Send,
    callback: F,
) -> SearchOutcome {
    let reader = ContentReader::new(
        cancelled,
        if query.searches_contents() {
            pdf_extractor()
        } else {
            None
        },
    );
    let callback = |item, line| {
        if !callback(item, line) {
            cancelled.store(true, Ordering::Relaxed);
            return false;
        }
        true
    };
    match search_location {
        SearchLocation::Path(tab_path) => thread::scope(|scope| {
            if query.searches_contents() {
                let phrases = query.content_phrases();
                let reader = &reader;
                let callback = &callback;
                scope.spawn(move || {
                    let phrases: Vec<&str> = phrases.iter().map(|p| p.text.as_str()).collect();
                    reader.apply_index(index(tab_path, &phrases), callback);
                });
            } else {
                reader.indexed.set(IndexedContent::default()).unwrap();
            }
            let opened;
            let tree = match tree {
                Some(tree) => tree,
                None => {
                    opened = TreeIndex::open(tab_path, show_hidden);
                    &opened
                }
            };
            let known = tree
                .earlier_entries(|name| query.matches_name(name))
                .filter(|(folder, _)| query.matches_folder(tab_path, folder.path()))
                .take(MAX_LOOKED_UP)
                .map(|(folder, position)| {
                    let entry = KnownEntry {
                        folder: folder.clone(),
                        position,
                        examined: AtomicBool::new(false),
                    };
                    (folder.path_of(position), entry)
                })
                .collect();
            TreeSearch {
                root: tab_path,
                tree,
                query,
                reader: &reader,
                cancelled,
                progress,
                callback: &callback,
                known,
                next: AtomicUsize::new(0),
                unkept: Mutex::default(),
                unkept_changed: Condvar::new(),
            }
            .run();
        }),
        SearchLocation::Recents => {
            reader.indexed.set(IndexedContent::default()).unwrap();
            let recent_files = match recently_used_xbel::parse_file() {
                Ok(recent_files) => recent_files,
                Err(err) => {
                    log::warn!("Error reading recent files: {err:?}");
                    return SearchOutcome::default();
                }
            };

            for bookmark in recent_files.bookmarks {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if !query.words_in_contents {
                    progress.checked.fetch_add(1, Ordering::Relaxed);
                }
                let path = uri_to_path(bookmark.href);
                if let Some(path) = path
                    && path.exists()
                {
                    let file_name = path.file_name();
                    if let Some(file_name) = file_name {
                        let file_name = file_name.to_string_lossy();
                        let folder = path.parent().unwrap_or(&path);
                        if query.matches_name(&file_name)
                            && query.matches_folder(Path::new("/"), folder)
                        {
                            match path.metadata() {
                                Ok(metadata) => {
                                    if let Some(found) = query.matches_entry(
                                        &path, &file_name, &metadata, &reader, progress,
                                    ) && !cancelled.load(Ordering::Relaxed)
                                        && !callback(
                                            SearchItem::Path(
                                                path.to_path_buf(),
                                                file_name.to_string(),
                                                metadata,
                                            ),
                                            found.line,
                                        )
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
                Trash::scan_search(|item| callback(item, None), query);
            }
        }
    }
    if reader.indexed.get().is_some_and(|index| !index.is_empty()) {
        log::info!(
            "LocalSearch matched {} files, which were not read",
            reader.indexed_answers.load(Ordering::Relaxed)
        );
    }
    SearchOutcome {
        pdf_extractor_missing: reader.pdf_skipped.load(Ordering::Relaxed),
        creation_time_missing: progress.creation_time_missing.load(Ordering::Relaxed),
        remote_contents_left_out: progress.remote_contents.load(Ordering::Relaxed),
    }
}

/// A one-page PDF showing `lines` in order, each a separate text operation
/// so the raw bytes never hold a phrase spanning two. A NUL in a comment
/// marks it binary, as real PDFs are.
#[cfg(test)]
pub(crate) fn text_pdf(lines: &[&str]) -> Vec<u8> {
    let mut text = String::from("BT /F1 12 Tf 72 720 Td");
    for line in lines {
        text.push_str(&format!(" ({line}) Tj"));
    }
    text.push_str(" ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
    ];
    let mut pdf = b"%PDF-1.4\n%\xe2\xe3\x00\xcf\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::index_memory::IndexMemory;
    use crate::scan::local_search::tests::{Behavior, StubFile, StubIndex, TestBus};
    use std::path::{Path, PathBuf};

    /// Searches `root` for `term` and returns the found paths relative to it.
    fn search(root: &Path, term: &str) -> Vec<String> {
        let tree = TreeIndex::open(root, false);
        search_tree(root, term, &tree, &SearchProgress::default())
    }

    fn search_tree(
        root: &Path,
        term: &str,
        tree: &TreeIndex,
        progress: &SearchProgress,
    ) -> Vec<String> {
        let found = Mutex::new(Vec::<PathBuf>::new());
        scan_search(
            &SearchLocation::Path(root.to_path_buf()),
            term,
            false,
            Some(tree),
            &AtomicBool::new(false),
            progress,
            |item, _| {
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

    #[test]
    fn files_are_found_by_name_and_contents_if_their_names_are_not_unicode() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            (&b"caf\xe9.txt"[..], "coffee"),
            (b"caf\xe8.html", "<p>coffee</p>"),
            (b"tea.txt", "tea"),
        ] {
            fs::write(dir.path().join(OsStr::from_bytes(name)), text).unwrap();
        }
        let both = ["caf\u{fffd}.html", "caf\u{fffd}.txt"];
        assert_eq!(search(dir.path(), "caf"), both);
        assert_eq!(search(dir.path(), "content:coffee"), both);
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

    /// Folders that do not fit into the memory of the index are searched all the same, and
    /// no result is found twice, whatever was kept of the folder.
    #[test]
    fn results_do_not_depend_on_the_memory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut expected = Vec::new();
        for folder in 0..20 {
            for file in 0..5 {
                let name = format!("folder-{folder}/deep/report-{file}.txt");
                write(root, &name, 1);
                expected.push(name);
            }
        }
        expected.sort();
        for limit in [0, 1_000, 4_000, 8_000, 16_000, usize::MAX] {
            let memory: &'static IndexMemory = Box::leak(Box::new(IndexMemory::new(limit)));
            // Again with what the first search leaves
            for _ in 0..2 {
                let tree = TreeIndex::open_in(memory, root, false);
                // Further terms use the same index
                for term in ["repor", "report", "REPORT"] {
                    let progress = SearchProgress::default();
                    let found = search_tree(root, term, &tree, &progress);
                    assert_eq!(found, expected, "{term} within {limit} bytes");
                    assert_eq!(progress.checked(), 20 + 20 + 100, "within {limit} bytes");
                }
                assert!(memory.used() <= limit);
            }
        }
    }

    #[test]
    fn words_match_in_any_order_and_can_be_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in [
            "annual report.txt",
            "Report annual.txt",
            "annual draft report.txt",
            "-x.txt",
        ] {
            write(root, name, 1);
        }
        assert_eq!(
            search(root, "annual report"),
            [
                "Report annual.txt",
                "annual draft report.txt",
                "annual report.txt"
            ]
        );
        assert_eq!(search(root, "\"annual report\""), ["annual report.txt"]);
        assert_eq!(
            search(root, "report -draft"),
            ["Report annual.txt", "annual report.txt"]
        );
        assert_eq!(
            search(root, "annual -\"annual report\" -draft"),
            ["Report annual.txt"]
        );
        assert_eq!(search(root, "\"-x\""), ["-x.txt"]);
        assert_eq!(search(root, "txt -\"").len(), 4, "a quote just opened");
        assert!(search(root, "  ").is_empty());
    }

    #[test]
    fn folders_can_be_chosen_and_excluded() {
        let dir = tempfile::tempdir().unwrap();
        // The searched folder has the name too, which must not matter
        let root = dir.path().join("skip");
        for name in [
            "a.txt",
            "Skip/a.txt",
            "deep/skip/more/a.txt",
            "deep/a.txt",
            "my dir/a.txt",
        ] {
            write(&root, name, 1);
        }
        let expected = ["a.txt", "deep/a.txt", "my dir/a.txt"];
        assert_eq!(search(&root, "a.txt -in:skip"), expected);
        assert_eq!(search(&root, "type:folder -in:SKIP"), ["deep", "my dir"]);
        assert_eq!(
            search(&root, "a.txt in:deep"),
            ["deep/a.txt", "deep/skip/more/a.txt"]
        );
        assert_eq!(search(&root, "in:\"my dir\""), ["my dir/a.txt"]);
        // The same where the index has no memory
        let memory: &'static IndexMemory = Box::leak(Box::new(IndexMemory::new(0)));
        let tree = TreeIndex::open_in(memory, &root, false);
        let progress = SearchProgress::default();
        assert_eq!(
            search_tree(&root, "a.txt -in:skip", &tree, &progress),
            expected
        );
    }

    #[test]
    fn files_are_found_by_their_time() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "new.txt", 1);
        write(root, "old.txt", 1);
        let old = SystemTime::now() - Duration::from_secs(48 * 60 * 60);
        fs::File::options()
            .write(true)
            .open(root.join("old.txt"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(search(root, "modified<6h"), ["new.txt"]);
        assert_eq!(search(root, "modified>1d txt"), ["old.txt"]);
        assert_eq!(search(root, "modified>1d modified<3d"), ["old.txt"]);
        assert!(search(root, "modified>3d").is_empty());
        if fs::metadata(root).unwrap().created().is_ok() {
            assert_eq!(search(root, "created<1h"), ["new.txt", "old.txt"]);
        }
    }

    #[test]
    fn documents_are_searched_by_their_text() {
        fn zip(path: PathBuf, parts: &[(&str, &str)]) {
            let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
            for (name, text) in parts {
                let options = zip::write::SimpleFileOptions::default();
                zip.start_file(*name, options).unwrap();
                io::Write::write_all(&mut zip, text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Split by markup, so that the stored bytes do not hold the phrase
        let html = "<p>annual bud<b>get</b></p>";
        zip(
            root.join("book.epub"),
            &[
                ("a.xhtml", "<p>annual</p>"),
                ("b.xhtml", html),
                ("c.css", "stylish"),
            ],
        );
        zip(root.join("book.fb2.zip"), &[("book.fb2", html)]);
        zip(
            root.join("letter.docx"),
            &[("word/document.xml", html), ("word/styles.xml", "stylish")],
        );
        zip(root.join("sheet.xlsx"), &[("xl/sharedStrings.xml", html)]);
        zip(root.join("talk.pptx"), &[("ppt/slides/slide1.xml", html)]);
        zip(
            root.join("text.odt"),
            &[("content.xml", html), ("meta.xml", "stylish")],
        );
        zip(root.join("other.zip"), &[("content.xml", html)]);
        fs::write(root.join("page.html"), html).unwrap();
        fs::write(root.join("note.rtf"), r"{\rtf1 annual bud{\b get}}").unwrap();
        fs::write(root.join("broken.docx"), b"PK\x03\x04 annual budget").unwrap();

        assert_eq!(
            search(root, "content:\"annual budget\""),
            [
                "book.epub",
                "book.fb2.zip",
                "letter.docx",
                "note.rtf",
                "page.html",
                "sheet.xlsx",
                "talk.pptx",
                "text.odt"
            ]
        );
        assert_eq!(
            search(root, "content:budget type:epub,odt"),
            ["book.epub", "text.odt"]
        );
        assert!(search(root, "content:stylish").is_empty());
        assert_eq!(
            search(root, "content:<b>get"),
            ["page.html"],
            "markup is found as stored"
        );
    }

    /// Selecting all results to delete them must not take the searched folder with them.
    #[test]
    fn the_searched_folder_is_not_among_the_results() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("reports");
        write(&root, "report.txt", 1);
        write(&root, "deep/reports/notes.txt", 1);

        let expected = ["deep/reports", "report.txt"];
        assert_eq!(search(&root, "report"), expected);
        // Nor when an earlier search of the folder is known
        assert_eq!(search(&root, "report"), expected);
        assert_eq!(search(&root, "type:folder"), ["deep", "deep/reports"]);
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
    fn content_search_counts_what_it_looked_at_and_read() {
        let dir = content_tree();
        let root = dir.path();
        let count = |term: &str| {
            let progress = SearchProgress::default();
            scan_search(
                &SearchLocation::Path(root.to_path_buf()),
                term,
                false,
                None,
                &AtomicBool::new(false),
                &progress,
                |_, _| true,
            );
            (progress.checked(), progress.read())
        };

        // Nine visible entries; the six regular files are read, not the
        // folders or the FIFO.
        assert_eq!(count("content:budget"), (9, 6));
        // Only files with a matching name are read.
        assert_eq!(count("notes content:budget"), (9, 1));
        // A name search reads nothing.
        assert_eq!(count("budget"), (9, 0));
    }

    /// A disposable tree of PDFs and text files, some containing the phrase.
    fn pdf_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |name: &str, contents: &[u8]| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        put(
            "minutes.pdf",
            &text_pdf(&["Agenda: the QUARTERLY ", "Budget review"]),
        );
        // The content decides, not the name.
        put(
            "deep/scan",
            &text_pdf(&["Notes on the quarterly ", "budget"]),
        );
        put("other.pdf", &text_pdf(&["Holiday plans"]));
        put("broken.pdf", b"%PDF-1.4\nquarterly budget, not a real PDF");
        put("plain.pdf", b"the quarterly budget, as plain text");
        put("notes.txt", b"quarterly budget");
        dir
    }

    /// Searches `root` for `term` with the given PDF extractor.
    fn search_with(
        root: &Path,
        term: &str,
        pdf_extractor: Option<PathBuf>,
    ) -> (Vec<String>, SearchOutcome) {
        let found = Mutex::new(Vec::<String>::new());
        let outcome = scan_search_with(
            &SearchLocation::Path(root.to_path_buf()),
            term,
            false,
            None,
            &AtomicBool::new(false),
            &SearchProgress::default(),
            || pdf_extractor,
            |_, _| IndexedContent::default(),
            |item, _| {
                let SearchItem::Path(path, ..) = item else {
                    panic!("a folder search found a trash item");
                };
                let path = path.strip_prefix(root).unwrap().to_string_lossy();
                found.lock().unwrap().push(path.into_owned());
                true
            },
        );
        let mut found = found.into_inner().unwrap();
        found.sort();
        (found, outcome)
    }

    #[test]
    fn content_phrase_finds_text_in_pdfs() {
        let extractor = find_program(PDF_EXTRACTOR)
            .expect("pdftotext (poppler-utils) is needed to test PDF content search");
        let dir = pdf_tree();
        let root = dir.path();
        let raw = fs::read(root.join("minutes.pdf")).unwrap();
        assert!(raw.contains(&0));
        assert!(!String::from_utf8_lossy(&raw).contains("QUARTERLY Budget"));

        let find = |term: &str| search_with(root, term, Some(extractor.clone()));
        assert_eq!(
            find("content:\"quarterly budget\""),
            (
                vec![
                    "deep/scan".to_string(),
                    "minutes.pdf".to_string(),
                    "notes.txt".to_string(),
                    "plain.pdf".to_string(),
                ],
                SearchOutcome::default()
            )
        );
        assert_eq!(find("content:holiday type:pdf").0, ["other.pdf"]);
        assert_eq!(find("min content:review content:agenda").0, ["minutes.pdf"]);
        assert!(find("content:\"absent phrase\"").0.is_empty());
        // The real `scan_search` finds the installed extractor.
        assert_eq!(search(root, "content:holiday"), ["other.pdf"]);
    }

    #[test]
    fn plain_words_are_also_found_in_contents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |name: &str, text: &[u8]| {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), text).unwrap();
        };
        put("budget report.txt", b"the budget report");
        put("report.txt", b"about the Budget");
        put("deep/notes.txt", b"a report, with the budget");
        put("deep/scan.pdf", &text_pdf(&["budget ", "report"]));
        put("half.txt", b"only a report");
        put("binary.bin", b"\0budget report");
        fs::create_dir(root.join("report")).unwrap();
        let contents = |term: &str| {
            let found = Mutex::new(Vec::new());
            let progress = SearchProgress::default();
            let outcome = scan_search_contents(
                &SearchLocation::Path(root.to_path_buf()),
                term,
                false,
                None,
                &AtomicBool::new(false),
                &progress,
                |item, _| {
                    let SearchItem::Path(_, name, _) = item else {
                        unreachable!()
                    };
                    found.lock().unwrap().push(name);
                    true
                },
            );
            assert_eq!(outcome, SearchOutcome::default());
            assert_eq!(progress.checked(), 0, "counted by the search for names");
            let mut found = found.into_inner().unwrap();
            found.sort();
            found
        };
        assert_eq!(search(root, "budget report"), ["budget report.txt"]);
        assert_eq!(
            contents("budget report"),
            ["notes.txt", "report.txt", "scan.pdf"]
        );
        assert_eq!(contents("\"budget report\""), ["scan.pdf"]);
        assert_eq!(contents("budget type:pdf"), ["scan.pdf"]);
        assert_eq!(contents("budget name:*.txt -notes"), ["report.txt"]);
        // Asked for already, too short, or nothing to look for
        for term in [
            "content:budget",
            "budget content:report",
            "re",
            "type:pdf",
            "",
        ] {
            assert_eq!(contents(term), [""; 0], "{term:?}");
        }
    }

    #[test]
    fn the_line_with_the_first_phrase_found_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let reader = ContentReader::new(&cancelled, find_program(PDF_EXTRACTOR));
        let budget = ContentPhrase::new("budget").unwrap();
        let report = ContentPhrase::new("report").unwrap();
        let line = |name: &str, text: &[u8]| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            match reader.file_contains(&path, &[&budget, &report]).unwrap() {
                Answer::Found(ContentMatch { line: Some(line) }) => {
                    [line.before, line.found, line.after].concat()
                }
                other => panic!("{name}: {other:?}"),
            }
        };
        assert_eq!(line("a.txt", b"x\na Budget b\na report"), "a Budget b");
        assert_eq!(
            line("a.html", b"<p class=x>the <b>budget</b> report</p>"),
            "the budget report"
        );
        assert_eq!(
            line("a.pdf", &text_pdf(&["the budget ", "report"])),
            "the budget report"
        );
        // Across the chunks that are read, wherever these end
        for shift in 0..40 {
            let mut text = vec![b'x'; CONTENT_CHUNK - shift];
            text.extend_from_slice(b"\nthe budget of the report\n");
            assert_eq!(
                line("long.txt", &text),
                "the budget of the report",
                "{shift}"
            );
        }
    }

    #[test]
    fn phrases_are_found_however_a_document_writes_them() {
        let finds = |phrase: &str, text: &str| {
            let phrase = ContentPhrase::new(phrase).unwrap();
            phrase.regex.is_match(text.as_bytes())
        };
        assert!(finds("quarterly budget", "the Quarterly\n    budget"));
        assert!(finds("quarterly budget", "quarterly\u{a0}budget"));
        assert!(!finds("quarterly budget", "quarterlybudget"));
        assert!(!finds("quarterly budget", "quarterly, budget"));
        assert!(finds("Office files", "o\u{fb03}ce \u{fb01}les") && finds("office", "OFFICE"));
        assert!(finds("difficult", "di\u{fb00}icult") && finds("offline", "of\u{fb02}ine"));
        assert!(finds("don't", "don\u{2019}t") && finds("don\u{2019}t", "don't"));
        assert!(finds("a.b*c", "a.b*c") && !finds("a.b*c", "aXbbc"));
    }

    #[test]
    fn a_phrase_over_two_lines_of_a_pdf_is_found() {
        let extractor = find_program(PDF_EXTRACTOR).expect("pdftotext is needed for this test");
        let dir = tempfile::tempdir().unwrap();
        let lines = ["the quarterly) Tj 0 -14 Td (budget"];
        fs::write(dir.path().join("wrapped.pdf"), text_pdf(&lines)).unwrap();
        assert_eq!(
            search_with(dir.path(), "content:\"quarterly budget\"", Some(extractor)).0,
            ["wrapped.pdf"]
        );
    }

    #[test]
    fn missing_pdf_extractor_is_reported_and_other_files_still_match() {
        let dir = pdf_tree();
        let root = dir.path();
        let missing = SearchOutcome {
            pdf_extractor_missing: true,
            ..Default::default()
        };

        assert_eq!(
            search_with(root, "content:\"quarterly budget\"", None),
            (
                vec!["notes.txt".to_string(), "plain.pdf".to_string()],
                missing
            )
        );
        assert_eq!(
            search_with(root, "content:holiday", None),
            (Vec::new(), missing)
        );
        // Searches that read no PDF do not report it.
        assert_eq!(
            search_with(root, "notes content:budget", None),
            (vec!["notes.txt".to_string()], SearchOutcome::default())
        );
        assert_eq!(
            search_with(root, "type:pdf", None),
            (
                ["broken.pdf", "minutes.pdf", "other.pdf", "plain.pdf"]
                    .map(String::from)
                    .to_vec(),
                SearchOutcome::default()
            )
        );
        // An extractor that cannot run fails only its PDFs.
        let (found, outcome) =
            search_with(root, "content:budget", Some(root.join("no-such-extractor")));
        assert_eq!(found, ["notes.txt", "plain.pdf"]);
        assert_eq!(outcome, SearchOutcome::default());
    }

    #[test]
    fn cancelling_stops_a_running_pdf_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // A stand-in extractor that prints nothing for a long time.
        let extractor = root.join("slow-extractor");
        let started = root.join("started");
        fs::write(
            &extractor,
            format!("#!/bin/sh\ntouch '{}'\nexec sleep 30\n", started.display()),
        )
        .unwrap();
        fs::set_permissions(&extractor, fs::Permissions::from_mode(0o755)).unwrap();
        let pdf = root.join("a.pdf");
        fs::write(&pdf, text_pdf(&["budget"])).unwrap();
        let budget = ContentPhrase::new("budget").unwrap();
        let phrases = [&budget];

        // Another test forking while the script was open for writing makes
        // running it fail with "text file busy" for a moment.
        for _ in 0..5 {
            let cancelled = AtomicBool::new(false);
            let reader = ContentReader::new(&cancelled, Some(extractor.clone()));
            let start = std::time::Instant::now();
            let found = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(300));
                    cancelled.store(true, Ordering::Relaxed);
                });
                reader.file_contains(&pdf, &phrases)
            });
            if started.exists() {
                assert_eq!(found.unwrap(), Answer::Missing);
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "extraction stopped after {:?}",
                    start.elapsed()
                );
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("the stand-in extractor never ran");
    }

    /// Searches `root` for `term` without a PDF extractor, taking the
    /// answers of LocalSearch on the bus at `bus`.
    fn search_indexed(root: &Path, term: &str, bus: &str) -> (Vec<String>, SearchOutcome) {
        let found = Mutex::new(Vec::<String>::new());
        let cancelled = AtomicBool::new(false);
        let outcome = scan_search_with(
            &SearchLocation::Path(root.to_path_buf()),
            term,
            false,
            None,
            &cancelled,
            &SearchProgress::default(),
            || None,
            |root, phrases| local_search::query(Some(bus), root, phrases, &cancelled),
            |item, _| {
                let SearchItem::Path(path, ..) = item else {
                    panic!("a folder search found a trash item");
                };
                let path = path.strip_prefix(root).unwrap().to_string_lossy();
                found.lock().unwrap().push(path.into_owned());
                true
            },
        );
        let mut found = found.into_inner().unwrap();
        found.sort();
        (found, outcome)
    }

    /// A disposable folder `inside` and its sibling `inside-not`, with what a
    /// stub LocalSearch knows about their files.
    fn indexed_tree() -> (tempfile::TempDir, PathBuf, Vec<StubFile>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("inside");
        let put = |name: &str, contents: &[u8]| {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        };
        // A document only the index can read.
        let report = put("inside/report.odt", b"PK\x03\x04\0compressed");
        let scan = put("inside/deep/scan.pdf", &text_pdf(&["quarterly budget"]));
        let miss = put("inside/miss.txt", b"Holiday plans");
        // The phrase is only in markup, which the indexed text leaves out.
        let page = put(
            "inside/page.html",
            b"<meta name=\"quarterly budget\"><p>Welcome</p>",
        );
        // Changed after it was indexed: read again.
        let stale = put("inside/stale.txt", b"the quarterly budget");
        put("inside/unindexed.txt", b"Quarterly Budget");
        let hidden = put("inside/.hidden/secret.odt", b"PK\0");
        let far = put("inside-not/far.odt", b"PK\0");
        let mut stale = StubFile::current(&stale, "nothing yet");
        stale.modified = "2001-01-01T00:00:00Z".to_string();
        let files = vec![
            StubFile::current(&report, "The QUARTERLY budget, 2027"),
            StubFile::current(&scan, "quarterly budget"),
            StubFile::current(&miss, "Holiday plans"),
            StubFile::current(&page, "Welcome"),
            stale,
            StubFile::current(&hidden, "quarterly budget"),
            StubFile::current(&far, "quarterly budget"),
        ];
        (dir, root, files)
    }

    #[test]
    fn content_search_takes_scoped_answers_from_a_stub_index() {
        let (_dir, root, files) = indexed_tree();
        let bus = TestBus::start();
        let roots = Arc::new(Mutex::new(Vec::new()));
        let service = local_search::tests::serve(
            &bus,
            StubIndex {
                files: files.clone(),
                behavior: Behavior::Scoped,
                roots: roots.clone(),
            },
        );
        let term = "content:\"quarterly budget\"";
        let (found, outcome) = search_indexed(&root, term, &bus.address);
        assert_eq!(
            found,
            [
                "deep/scan.pdf",
                "page.html",
                "report.odt",
                "stale.txt",
                "unindexed.txt"
            ]
        );
        // The index read the PDF, so no extractor was missed.
        assert_eq!(outcome, SearchOutcome::default());
        assert_eq!(
            *roots.lock().unwrap(),
            [format!("file://{}/", root.display())]
        );
        // Name and type filters still apply to indexed answers.
        assert_eq!(
            search_indexed(&root, "rep content:budget type:odt", &bus.address).0,
            ["report.odt"]
        );
        assert_eq!(
            search_indexed(&root, "rep content:budget type:odt size<=1", &bus.address).0,
            Vec::<String>::new()
        );
        // A search without `content:` does not ask the index.
        assert_eq!(
            search_indexed(&root, "report", &bus.address).0,
            ["report.odt"]
        );
        assert_eq!(roots.lock().unwrap().len(), 3);

        // Without LocalSearch, or with one that fails, the same search reads
        // the files itself.
        drop(service);
        let direct = (
            vec![
                "page.html".to_string(),
                "stale.txt".to_string(),
                "unindexed.txt".to_string(),
            ],
            SearchOutcome {
                pdf_extractor_missing: true,
                ..Default::default()
            },
        );
        assert_eq!(search_indexed(&root, term, &bus.address), direct);
        let missing = format!("unix:path={}", root.join("no-bus").display());
        assert_eq!(search_indexed(&root, term, &missing), direct);
        for behavior in [Behavior::Fails, Behavior::Garbage] {
            let _service = local_search::tests::serve(
                &bus,
                StubIndex {
                    files: files.clone(),
                    behavior,
                    roots: Default::default(),
                },
            );
            assert_eq!(search_indexed(&root, term, &bus.address), direct);
        }
    }

    #[test]
    fn direct_matches_arrive_before_index_and_are_merged_once() {
        let (_dir, root, mut files) = indexed_tree();
        files.push(StubFile::current(
            &root.join("unindexed.txt"),
            "quarterly budget",
        ));
        let bus = TestBus::start();
        let _service = local_search::tests::serve(
            &bus,
            StubIndex {
                files,
                behavior: Behavior::Scoped,
                roots: Default::default(),
            },
        );
        let cancelled = &AtomicBool::new(false);
        let address = bus.address.as_str();
        let (release, wait) = mpsc::channel();
        let found = Mutex::new(Vec::new());
        let outcome = scan_search_with(
            &SearchLocation::Path(root.clone()),
            "content:budget size>=1",
            false,
            None,
            cancelled,
            &SearchProgress::default(),
            || None,
            move |root, phrases| {
                // Do not publish an answer until all direct matches have arrived.
                wait.recv_timeout(Duration::from_secs(5))
                    .expect("waiting for direct matches");
                local_search::query(Some(address), root, phrases, cancelled)
            },
            |item, _| {
                let SearchItem::Path(path, ..) = item else {
                    unreachable!()
                };
                let mut found = found.lock().unwrap();
                found.push(path.strip_prefix(&root).unwrap().to_path_buf());
                if found.len() == 3 {
                    found.sort();
                    assert_eq!(
                        *found,
                        ["page.html", "stale.txt", "unindexed.txt"].map(PathBuf::from)
                    );
                    release.send(()).unwrap();
                }
                true
            },
        );
        let mut found = found.into_inner().unwrap();
        found.sort();
        assert_eq!(
            found,
            [
                "deep/scan.pdf",
                "page.html",
                "report.odt",
                "stale.txt",
                "unindexed.txt"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(outcome, SearchOutcome::default());
    }

    #[test]
    fn index_recovers_earlier_misses_and_avoids_later_reads() {
        let (_dir, root, files) = indexed_tree();
        let bus = TestBus::start();
        let _service = local_search::tests::serve(
            &bus,
            StubIndex {
                files,
                behavior: Behavior::Scoped,
                roots: Default::default(),
            },
        );
        let cancelled = AtomicBool::new(false);
        let reader = ContentReader::new(&cancelled, None);
        let budget = ContentPhrase::new("budget").unwrap();
        let phrases = [&budget];
        let scan = root.join("deep/scan.pdf");
        let metadata = fs::metadata(&scan).unwrap();
        assert_eq!(reader.entry_contains(&scan, &metadata, &phrases), None);

        let indexed = local_search::query(Some(&bus.address), &root, &["budget"], &cancelled);
        let recovered = Mutex::new(Vec::new());
        reader.apply_index(indexed, &|item, _| {
            let SearchItem::Path(path, ..) = item else {
                unreachable!()
            };
            recovered.lock().unwrap().push(path);
            true
        });
        assert_eq!(recovered.into_inner().unwrap(), [scan]);
        assert!(!reader.pdf_skipped.load(Ordering::Relaxed));

        let report = root.join("report.odt");
        assert_eq!(
            reader.entry_contains(&report, &fs::metadata(&report).unwrap(), &phrases),
            Some(ContentMatch::default())
        );
        assert_eq!(reader.indexed_answers.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn stopping_after_a_direct_match_cancels_the_waiting_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("match.txt"), "budget").unwrap();
        let bus = TestBus::start();
        let roots = Arc::new(Mutex::new(Vec::new()));
        let _service = local_search::tests::serve(
            &bus,
            StubIndex {
                files: Vec::new(),
                behavior: Behavior::Hangs,
                roots: roots.clone(),
            },
        );
        let cancelled = AtomicBool::new(false);
        let start = std::time::Instant::now();
        let found = AtomicU64::new(0);
        scan_search_with(
            &SearchLocation::Path(root.to_path_buf()),
            "content:budget",
            false,
            None,
            &cancelled,
            &SearchProgress::default(),
            || None,
            |root, phrases| local_search::query(Some(&bus.address), root, phrases, &cancelled),
            |_, _| {
                // The direct read can complete even before the query reaches the service.
                while roots.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(5) {
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(!roots.lock().unwrap().is_empty());
                found.fetch_add(1, Ordering::Relaxed);
                false
            },
        );
        assert_eq!(found.load(Ordering::Relaxed), 1);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// The app searches in a blocking task of its Tokio runtime.
    #[test]
    fn index_is_asked_from_a_blocking_task() {
        let (dir, root, files) = indexed_tree();
        let bus = TestBus::start();
        let _service = local_search::tests::serve(
            &bus,
            StubIndex {
                files,
                behavior: Behavior::Scoped,
                roots: Default::default(),
            },
        );
        let address = bus.address.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let found = runtime
            .block_on(async {
                tokio::task::spawn_blocking(move || {
                    search_indexed(&root, "content:budget type:odt", &address).0
                })
                .await
            })
            .unwrap();
        assert_eq!(found, ["report.odt"]);
        drop(dir);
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
            None,
            &cancelled,
            &SearchProgress::default(),
            |_, _| {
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
            None,
            &cancelled,
            &SearchProgress::default(),
            |_, _| {
                found.fetch_add(1, Ordering::SeqCst);
                true
            },
        );
        assert_eq!(found.into_inner(), 0);
        let budget = ContentPhrase::new("budget").unwrap();
        let phrases = [&budget];
        let path = root.join("0.txt");
        let not_cancelled = AtomicBool::new(false);
        let reader = ContentReader::new(&not_cancelled, None);
        assert!(matches!(
            reader.file_contains(&path, &phrases).unwrap(),
            Answer::Found(_)
        ));
        let reader = ContentReader::new(&cancelled, None);
        assert_eq!(
            reader.file_contains(&path, &phrases).unwrap(),
            Answer::Missing
        );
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

    fn facts(name: &str, is_dir: bool, size: u64) -> EntryFacts<'_> {
        EntryFacts {
            name,
            is_dir,
            size,
            modified: None,
            created: None,
        }
    }

    #[test]
    fn kinds_can_be_chosen_and_excluded() {
        let keeps = |term: &str, name: &str| {
            let query = SearchQuery::parse(term).unwrap();
            query.matches_name(name) && query.matches_filters(&facts(name, false, 0))
        };
        assert!(keeps("audio:", "a.mp3") && !keeps("audio:", "a.mp4"));
        assert!(keeps("audio: beethoven", "Beethoven 5.flac"));
        assert!(keeps("audio:beethoven", "Beethoven 5.flac"));
        assert!(!keeps("audio:beethoven", "Bach.flac"));
        assert!(keeps("document:", "a.EPUB") && !keeps("document:", "a.png"));
        assert!(keeps("archive: code:", "a.rs") && keeps("archive: code:", "a.tar.gz"));
        assert!(!keeps("-image:", "a.png") && keeps("-image:", "a.txt"));
        assert!(!keeps("document: -type:pdf", "a.pdf") && keeps("document: -type:pdf", "a.odt"));
        assert!(!keeps("code:", ".rs") && !keeps("type:code", "rs"));
    }

    #[test]
    fn spaces_may_be_around_the_value_of_a_filter() {
        let same = |spaced: &str, joined: &str| {
            let now = Zoned::now();
            let parse = |term| format!("{:?}", SearchQuery::parse_at(term, &now).unwrap());
            assert_eq!(parse(spaced), parse(joined), "{spaced}");
        };
        same("content: destination", "content:destination");
        same("a  Content:   destination  b", "a Content:destination b");
        same("content: \"two words\" c", "content:\"two words\" c");
        same("content: one content: two", "content:one content:two");
        same("type: pdf in: work name: *.x", "type:pdf in:work name:*.x");
        same("-in: backup -type: pdf", "-in:backup -type:pdf");
        same("size > 5MB", "size>5MB");
        same("size >= 5MB size <9MB", "size>=5MB size<9MB");
        same("modified < 6h created: today", "modified<6h created:today");
        // Not values: another filter, an exclusion, and words that only look like filters
        same("content: type:pdf", "\"content:\" type:pdf");
        same("content: -draft", "\"content:\" -draft");
        same(
            "size matters in name",
            "\"size\" \"matters\" \"in\" \"name\"",
        );
        same("audio: beethoven", "audio:beethoven");
        same("content:", "\"content:\"");
    }

    #[test]
    fn names_can_be_matched_by_patterns() {
        let keeps = |term: &str, name: &str| SearchQuery::parse(term).unwrap().matches_name(name);
        assert!(keeps("name:*.tar.*", "Backup.TAR.gz") && !keeps("name:*.tar.*", "tar.gz"));
        assert!(keeps("name:report", "Report") && !keeps("name:report", "report.txt"));
        assert!(keeps("name:img_????.jpg", "IMG_0042.jpg"));
        assert!(!keeps("name:img_????.jpg", "IMG_00042.jpg"));
        assert!(keeps("name:\"a b*\"", "A b\nc") && !keeps("name:a.c", "abc"));
        assert!(keeps("name:?", "é") && !keeps("name:?", "éé"));

        assert!(keeps(r"regex:^img_\d{4}", "IMG_0042.jpg"));
        assert!(!keeps(r"regex:^img_\d{4}", "my IMG_0042.jpg"));
        assert!(keeps(r"regex:(?-i)^IMG", "IMG") && !keeps(r"regex:(?-i)^IMG", "img"));
        assert!(keeps("regex:\"a b$\" -regex:^x", "a b") && !keeps("regex:b$ -regex:^x", "xb"));
        assert!(!keeps("report -name:*.bak", "report.bak"));
        // Not yet a pattern, or not a valid one: part of the name
        assert!(!keeps("regex:(", "a") && keeps("regex:(", "regex:("));
        assert!(!keeps("name:", "a") && keeps("name:", "my name: x"));
    }

    #[test]
    fn a_creation_time_that_is_not_known_is_noted() {
        let query = SearchQuery::parse("created<1d type:txt").unwrap();
        let progress = SearchProgress::default();
        let noted = || progress.creation_time_missing.load(Ordering::Relaxed);
        assert!(!query.passes(&facts("a.pdf", false, 0), &progress));
        assert!(!noted(), "left out for its type");
        let known = EntryFacts {
            created: Some(SystemTime::now()),
            ..facts("a.txt", false, 0)
        };
        assert!(query.passes(&known, &progress) && !noted());
        assert!(!query.passes(&facts("a.txt", false, 0), &progress));
        assert!(noted());
    }

    #[test]
    fn matches_types_and_size_bounds() {
        let query = SearchQuery::parse("type:tar.gz,text/plain,video/*").unwrap();
        assert!(query.matches_name("anything"));
        assert!(query.matches_filters(&facts("backup.TAR.GZ", false, 0)));
        assert!(!query.matches_filters(&facts("backup.gz", false, 0)));
        assert!(!query.matches_filters(&facts("tar.gz", false, 0)));
        assert!(query.matches_filters(&facts("notes.txt", false, 0)));
        assert!(query.matches_filters(&facts("clip.mp4", false, 0)));
        assert!(!query.matches_filters(&facts("photo.png", false, 0)));
        assert!(!query.matches_filters(&facts("notes.txt", true, 0)));

        let query = SearchQuery::parse("size>10 size>=5 size<100 size<=200").unwrap();
        assert!(!query.matches_filters(&facts("a", false, 10)));
        assert!(query.matches_filters(&facts("a", false, 11)));
        assert!(query.matches_filters(&facts("a", false, 99)));
        assert!(!query.matches_filters(&facts("a", false, 100)));
        assert!(!query.matches_filters(&facts("a", true, 50)));

        let query = SearchQuery::parse("size<0").unwrap();
        assert!(!query.matches_filters(&facts("empty", false, 0)));

        let query = SearchQuery::parse("type:file").unwrap();
        assert!(query.matches_filters(&facts("a", false, 0)));
        assert!(!query.matches_filters(&facts("a", true, 0)));
    }
}
