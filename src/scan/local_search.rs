//! Content matches from LocalSearch, the desktop's file indexer (formerly
//! Tracker), so a content search need not read the files it knows to match.
//!
//! The index is only asked while LocalSearch runs; it is never started for a
//! search. Only its matches are used, and only for files whose indexed text was
//! extracted after their last change. The index cannot say that a file does not
//! match, as its text may leave out markup or be cut short, so every other file,
//! and every file when the index cannot answer, is read as before.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::future::Future;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

use crate::scan::uri_to_path;

/// The bus name of LocalSearch's SPARQL endpoint on the session bus.
pub const SERVICE: &str = "org.freedesktop.LocalSearch3";
const OBJECT_PATH: &str = "/org/freedesktop/Tracker3/Endpoint";
const INTERFACE: &str = "org.freedesktop.Tracker3.Endpoint";

/// How long the search waits for indexed matches while reading files itself.
const TIMEOUT: Duration = Duration::from_secs(20);
/// How often waiting for the answers checks whether the search was cancelled.
const POLL: Duration = Duration::from_millis(50);
/// The largest answer taken from the index; a larger one is not used.
const MAX_ANSWER_BYTES: usize = 64 << 20;
/// The most columns a row of answers may have.
const MAX_COLUMNS: usize = 64;

static USE_DESKTOP_INDEX: AtomicBool = AtomicBool::new(false);

/// Sets whether content searches ask LocalSearch, if it runs, before reading files.
pub fn set_use_desktop_index(use_it: bool) {
    USE_DESKTOP_INDEX.store(use_it, Ordering::Relaxed);
}

pub(super) fn uses_desktop_index() -> bool {
    USE_DESKTOP_INDEX.load(Ordering::Relaxed)
}

/// The files of one folder whose indexed text contains every phrase, with
/// their modification times in whole seconds since the Unix epoch; empty
/// when LocalSearch was not asked or could not answer.
#[derive(Clone, Debug, Default)]
pub struct IndexedContent {
    matches: HashMap<PathBuf, i64>,
}

impl IndexedContent {
    /// Whether the index found every phrase in the file at `path` as
    /// `metadata` describes it now. `false` says nothing about the file.
    pub fn contains(&self, path: &Path, metadata: &std::fs::Metadata) -> bool {
        // Text cut short is the start of the whole text, so a match holds.
        self.matches
            .get(path)
            .is_some_and(|&modified| modified == metadata.mtime())
    }

    /// Whether the index found every phrase in some version of the file at `path`.
    pub fn knows(&self, path: &Path) -> bool {
        self.matches.contains_key(path)
    }

    /// Number of files the index matched.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.matches.len()
    }

    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }
}

/// Asks LocalSearch which indexed files under `root` contain every phrase,
/// ignoring case. `bus` is the address of the bus to use, the session bus if
/// `None`. Returns no matches if LocalSearch is not running or fails, or once
/// `cancelled` is set.
pub fn query(
    bus: Option<&str>,
    root: &Path,
    phrases: &[&str],
    cancelled: &AtomicBool,
) -> IndexedContent {
    let start = Instant::now();
    match ask(bus, root, phrases, cancelled) {
        Ok(Some(matches)) => {
            log::info!(
                "LocalSearch matched {} files under {} in {:?}",
                matches.len(),
                root.display(),
                start.elapsed()
            );
            IndexedContent { matches }
        }
        Ok(None) => IndexedContent::default(),
        Err(err) => {
            log::info!("LocalSearch not used for {}: {}", root.display(), err);
            IndexedContent::default()
        }
    }
}

/// The SPARQL query for files under `~root` whose text contains each phrase
/// `~p0`, `~p1`, … and was extracted after their last change (LocalSearch
/// drops `tracker:extractorHash` when a file changes).
fn sparql(phrases: usize) -> String {
    let found = (0..phrases)
        .map(|i| format!("CONTAINS(LCASE(?text), LCASE(~p{i}))"))
        .collect::<Vec<_>>()
        .join(" && ");
    format!(
        "SELECT ?url ?modified \
         WHERE {{ \
         ?file nie:url ?url ; nfo:fileLastModified ?modified ; tracker:extractorHash ?hash . \
         ?content nie:isStoredAs ?file ; nie:plainTextContent ?text . \
         FILTER (STRSTARTS(?url, ~root) && {found}) \
         }}"
    )
}

/// The `file://` address of folder `root` with a closing slash, escaped as
/// GLib and so LocalSearch escape file names. `None` for a relative path.
fn directory_uri(root: &Path) -> Option<String> {
    if !root.is_absolute() {
        return None;
    }
    let mut uri = String::from("file://");
    for &byte in root.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    if !uri.ends_with('/') {
        uri.push('/');
    }
    Some(uri)
}

/// Runs the query; `Ok(None)` if LocalSearch is not running or the search
/// was cancelled.
fn ask(
    bus: Option<&str>,
    root: &Path,
    phrases: &[&str],
    cancelled: &AtomicBool,
) -> Result<Option<HashMap<PathBuf, i64>>, Box<dyn std::error::Error>> {
    let Some(prefix) = directory_uri(root) else {
        return Ok(None);
    };
    if phrases.is_empty() {
        return Ok(None);
    }
    let (pipe_reader, pipe_writer) = io::pipe()?;
    // Set when the call ends without an answer, so reading stops.
    let failed = AtomicBool::new(false);
    let finished = AtomicBool::new(false);
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (asked, data) = thread::scope(|scope| {
        // The service writes the answers to the pipe while the call runs.
        let reading = scope.spawn(|| {
            let data = read_answers(pipe_reader, cancelled, &failed);
            // The service can close its pipe before replying to the method call.
            // Keep watching cancellation until the call itself has finished.
            while !finished.load(Ordering::Relaxed) {
                if cancelled.load(Ordering::Relaxed) {
                    let _ = cancel_tx.send(());
                    break;
                }
                thread::sleep(POLL);
            }
            data
        });
        let asked = zbus::block_on(call(
            bus,
            OwnedFd::from(pipe_writer),
            &prefix,
            phrases,
            cancel_rx,
        ));
        if !matches!(asked, Ok(true)) {
            failed.store(true, Ordering::Relaxed);
        }
        finished.store(true, Ordering::Relaxed);
        let data = reading
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("reading the answers panicked")));
        (asked, data)
    });
    if !asked? {
        return Ok(None);
    }
    let Some(data) = data? else {
        return Ok(None);
    };
    let rows = parse_rows(&data).ok_or("malformed answer")?;
    let mut matches = HashMap::new();
    for row in rows {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let [url, modified] = row[..] else {
            return Err(format!("{} columns in an answer instead of 2", row.len()).into());
        };
        let Some(path) = uri_to_path(url.to_string()) else {
            continue;
        };
        // The walk decides what is in the folder; other answers are not kept.
        if !path.starts_with(root) {
            continue;
        }
        let Ok(modified) = modified.parse::<jiff::Timestamp>() else {
            log::debug!("LocalSearch answer for {url} not understood: {row:?}");
            continue;
        };
        let modified = modified.as_second();
        // A file with several texts may match through more than one.
        matches
            .entry(path)
            .and_modify(|old: &mut i64| {
                if *old != modified {
                    // Disagreeing times never match the file.
                    *old = i64::MIN;
                }
            })
            .or_insert(modified);
    }
    Ok(Some(matches))
}

/// Calls the endpoint if LocalSearch runs, passing `output` for the answers.
/// `Ok(false)` if it does not run or `cancel` fired first.
async fn call(
    bus: Option<&str>,
    output: OwnedFd,
    prefix: &str,
    phrases: &[&str],
    cancel: tokio::sync::oneshot::Receiver<()>,
) -> zbus::Result<bool> {
    let calling = async {
        let builder = match bus {
            Some(address) => zbus::connection::Builder::address(address),
            None => zbus::connection::Builder::session(),
        };
        let connection = builder.method_timeout(TIMEOUT).build().await?;
        // Not started for a search: only a running indexer is asked.
        let running: bool = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(SERVICE,),
            )
            .await?
            .body()
            .deserialize()?;
        if !running {
            return Ok(false);
        }
        let names: Vec<String> = (0..phrases.len()).map(|i| format!("p{i}")).collect();
        let mut arguments: HashMap<&str, zbus::Variant<'_>> = names
            .iter()
            .zip(phrases)
            .map(|(name, phrase)| (name.as_str(), zbus::Variant::from(*phrase)))
            .collect();
        arguments.insert("root", zbus::Variant::from(prefix));
        let body = (sparql(phrases.len()), zbus::Fd::from(output), arguments);
        connection
            .call_method(Some(SERVICE), OBJECT_PATH, Some(INTERFACE), "Query", &body)
            .await?;
        // `body`, with this end of the pipe, is dropped here, so reading
        // ends once the service closes its end.
        Ok(true)
    };
    let mut calling = pin!(calling);
    let mut cancel = Some(cancel);
    std::future::poll_fn(move |cx| {
        if let Some(receiver) = cancel.as_mut()
            && let Poll::Ready(result) = pin!(receiver).poll(cx)
        {
            if result.is_ok() {
                return Poll::Ready(Ok(false));
            }
            // Reading ended on its own; the call decides.
            cancel = None;
        }
        calling.as_mut().poll(cx)
    })
    .await
}

/// Reads the answers until the service closes the pipe. `Ok(None)` once the
/// search is cancelled, the call `failed`, the time is
/// up or the answer is too large.
fn read_answers(
    mut pipe: io::PipeReader,
    cancelled: &AtomicBool,
    failed: &AtomicBool,
) -> io::Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + TIMEOUT;
    let mut data = Vec::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if failed.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return Ok(None);
        }
        let mut poll_fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut poll_fd, 1, POLL.as_millis() as libc::c_int) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if ready == 0 {
            continue;
        }
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(Some(data)),
            Ok(read) => {
                data.extend_from_slice(&buf[..read]);
                if data.len() > MAX_ANSWER_BYTES {
                    return Ok(None);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Splits the rows a TinySPARQL endpoint writes for a query: per row the
/// number of columns, a type and an end offset per column (each a 32-bit
/// integer in host byte order), then the values, each ending with a NUL at
/// its offset. `None` if the data is malformed.
fn parse_rows(mut data: &[u8]) -> Option<Vec<Vec<&str>>> {
    fn int(data: &mut &[u8]) -> Option<i32> {
        let (head, rest) = data.split_first_chunk::<4>()?;
        *data = rest;
        Some(i32::from_ne_bytes(*head))
    }

    let mut rows = Vec::new();
    while !data.is_empty() {
        let columns = usize::try_from(int(&mut data)?).ok()?;
        if columns == 0 || columns > MAX_COLUMNS {
            return None;
        }
        // Types are not needed: every value is read as text.
        data = data.get(columns * 4..)?;
        let mut ends = Vec::with_capacity(columns);
        for _ in 0..columns {
            ends.push(usize::try_from(int(&mut data)?).ok()?);
        }
        let size = ends.last()?.checked_add(1)?;
        let values = data.get(..size)?;
        data = &data[size..];
        let mut row = Vec::with_capacity(columns);
        let mut start = 0;
        for end in ends {
            if end < start || values.get(end) != Some(&0) {
                return None;
            }
            row.push(std::str::from_utf8(&values[start..end]).ok()?);
            start = end + 1;
        }
        rows.push(row);
    }
    Some(rows)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};

    /// A private message bus for one test, stopped when dropped.
    pub(crate) struct TestBus {
        child: Child,
        pub(crate) address: String,
        _dir: tempfile::TempDir,
    }

    impl TestBus {
        pub(crate) fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("bus.conf");
            fs::write(
                &config,
                format!(
                    "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
                     \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                     <busconfig><type>session</type>\
                     <listen>unix:dir={}</listen><auth>EXTERNAL</auth>\
                     <policy context=\"default\"><allow send_destination=\"*\"/>\
                     <allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>\n",
                    dir.path().display()
                ),
            )
            .unwrap();
            let mut child = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("dbus-daemon is needed to test the LocalSearch client");
            let mut address = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            assert!(!address.trim().is_empty(), "dbus-daemon printed no address");
            Self {
                child,
                address: address.trim().to_string(),
                _dir: dir,
            }
        }
    }

    impl Drop for TestBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// One file the stub index knows.
    #[derive(Clone)]
    pub(crate) struct StubFile {
        pub(crate) path: PathBuf,
        pub(crate) modified: String,
        pub(crate) text: String,
    }

    impl StubFile {
        /// The file at `path` as indexed now, holding `text`.
        pub(crate) fn current(path: &Path, text: &str) -> Self {
            let modified = fs::metadata(path).unwrap().mtime();
            Self {
                path: path.to_path_buf(),
                modified: jiff::Timestamp::from_second(modified).unwrap().to_string(),
                text: text.to_string(),
            }
        }
    }

    /// How the stub answers.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Behavior {
        /// Like LocalSearch: the files under `~root`.
        Scoped,
        /// Every file, ignoring `~root`.
        Unscoped,
        /// A D-Bus error.
        Fails,
        /// Bytes that are not rows.
        Garbage,
        /// No answer for a minute.
        Hangs,
        /// Closes its output before stalling the reply.
        ClosesThenHangs,
    }

    /// A stand-in for LocalSearch's endpoint that evaluates the query's
    /// parameters over its files as the real query does.
    pub(crate) struct StubIndex {
        pub(crate) files: Vec<StubFile>,
        pub(crate) behavior: Behavior,
        /// The `~root` parameter of each call.
        pub(crate) roots: Arc<Mutex<Vec<String>>>,
    }

    #[zbus::interface(name = "org.freedesktop.Tracker3.Endpoint")]
    impl StubIndex {
        async fn query(
            &self,
            query: String,
            output: zbus::OwnedFd,
            arguments: HashMap<String, zbus::OwnedVariant>,
        ) -> zbus::fdo::Result<Vec<String>> {
            let text = |name: &str| -> String {
                arguments
                    .get(name)
                    .and_then(|value| String::try_from(value.clone()).ok())
                    .unwrap_or_default()
            };
            let root = text("root");
            self.roots.lock().unwrap().push(root.clone());
            let phrases: Vec<String> = (0..)
                .map(|i| format!("p{i}"))
                .take_while(|name| arguments.contains_key(name.as_str()))
                .map(|name| text(&name).to_lowercase())
                .collect();
            assert_eq!(query, sparql(phrases.len()));
            let mut out = fs::File::from(std::os::fd::OwnedFd::from(output));
            match self.behavior {
                Behavior::Fails => {
                    return Err(zbus::fdo::Error::Failed("index broken".into()));
                }
                Behavior::Garbage => {
                    let _ = out.write_all(&[7, 0, 0, 0, 1, 2]);
                    return Ok(Vec::new());
                }
                Behavior::Hangs | Behavior::ClosesThenHangs => {
                    if self.behavior == Behavior::ClosesThenHangs {
                        drop(out);
                    }
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return Ok(Vec::new());
                }
                Behavior::Scoped | Behavior::Unscoped => {}
            }
            for file in &self.files {
                let url = directory_uri(&file.path).unwrap();
                let url = url.strip_suffix('/').unwrap();
                if self.behavior == Behavior::Scoped && !url.starts_with(&root) {
                    continue;
                }
                let lower = file.text.to_lowercase();
                if phrases.iter().all(|phrase| lower.contains(phrase.as_str())) {
                    let _ = out.write_all(&row(&[url, &file.modified]));
                }
            }
            Ok(["url", "modified"].map(String::from).to_vec())
        }
    }

    /// One row as a TinySPARQL endpoint writes it.
    fn row(values: &[&str]) -> Vec<u8> {
        let mut data = (values.len() as i32).to_ne_bytes().to_vec();
        for _ in values {
            data.extend_from_slice(&2i32.to_ne_bytes());
        }
        let mut end = 0usize;
        for (i, value) in values.iter().enumerate() {
            end += value.len() + usize::from(i > 0);
            data.extend_from_slice(&(end as i32).to_ne_bytes());
        }
        for value in values {
            data.extend_from_slice(value.as_bytes());
            data.push(0);
        }
        data
    }

    /// Serves `index` as LocalSearch on `bus` until the returned connection
    /// is dropped.
    pub(crate) fn serve(bus: &TestBus, index: StubIndex) -> zbus::Connection {
        zbus::block_on(async {
            zbus::connection::Builder::address(bus.address.as_str())
                .name(SERVICE)
                .serve_at(OBJECT_PATH, index)
                .build()
                .await
        })
        .unwrap()
    }

    #[test]
    fn parses_rows_as_tinysparql_writes_them() {
        // As TinySPARQL 3.12 wrote one row with a string, a date, a boolean
        // and an integer.
        let mut data = Vec::new();
        for int in [4, 2, 5, 7, 3, 18, 39, 44, 47] {
            data.extend_from_slice(&i32::to_ne_bytes(int));
        }
        data.extend_from_slice(b"file:///data/a.txt\x002026-12-09T10:00:00Z\x00true\x0028\x00");
        let twice = [data.clone(), data.clone()].concat();
        let expected = vec!["file:///data/a.txt", "2026-12-09T10:00:00Z", "true", "28"];
        assert_eq!(parse_rows(&data), Some(vec![expected.clone()]));
        assert_eq!(parse_rows(&twice), Some(vec![expected.clone(), expected]));
        assert_eq!(parse_rows(&[]), Some(vec![]));
        // Cut short anywhere, or with offsets that do not point at a NUL.
        for len in 1..data.len() {
            assert_eq!(parse_rows(&data[..len]), None, "cut at {len}");
        }
        let mut bad = data.clone();
        bad[20..24].copy_from_slice(&17i32.to_ne_bytes());
        assert_eq!(parse_rows(&bad), None);
        let mut past_the_values = data.clone();
        past_the_values[20..24].copy_from_slice(&60i32.to_ne_bytes());
        assert_eq!(parse_rows(&past_the_values), None);
        assert_eq!(parse_rows(&row(&["a", "b"])), Some(vec![vec!["a", "b"]]));
    }

    #[test]
    fn escapes_folder_addresses_as_glib_does() {
        assert_eq!(directory_uri(Path::new("/")).unwrap(), "file:///");
        assert_eq!(
            directory_uri(Path::new("/home/a b/Résumé #1 [x]/")).unwrap(),
            "file:///home/a%20b/R%C3%A9sum%C3%A9%20%231%20%5Bx%5D/"
        );
        assert_eq!(directory_uri(Path::new("relative")), None);
        // Escaped addresses come back as the same path.
        let path = Path::new("/tmp/50% off & more");
        let uri = directory_uri(path).unwrap();
        assert_eq!(
            uri_to_path(uri.trim_end_matches('/').to_string()).unwrap(),
            path
        );
    }

    #[test]
    fn stub_index_answers_only_for_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("inside");
        let outside = dir.path().join("inside-not");
        fs::create_dir_all(inside.join("deep")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let put = |path: PathBuf| {
            fs::write(&path, b"x").unwrap();
            path
        };
        let hit = put(inside.join("deep/hit.odt"));
        let miss = put(inside.join("miss.odt"));
        let far = put(outside.join("far.odt"));
        let files = vec![
            StubFile::current(&hit, "The QUARTERLY Budget"),
            StubFile::current(&miss, "Holiday plans"),
            StubFile::current(&far, "quarterly budget"),
        ];
        let bus = TestBus::start();
        let cancelled = AtomicBool::new(false);
        for behavior in [Behavior::Scoped, Behavior::Unscoped] {
            let roots = Arc::new(Mutex::new(Vec::new()));
            let _service = serve(
                &bus,
                StubIndex {
                    files: files.clone(),
                    behavior,
                    roots: roots.clone(),
                },
            );
            let indexed = query(
                Some(&bus.address),
                &inside,
                &["quarterly budget"],
                &cancelled,
            );
            // The folder's address is the scope; a sibling with the same
            // start is out of it, even if the service sends it.
            assert_eq!(
                *roots.lock().unwrap(),
                [format!("file://{}/", inside.display())]
            );
            assert_eq!(indexed.len(), 1);
            let metadata = |path: &Path| fs::metadata(path).unwrap();
            assert!(indexed.contains(&hit, &metadata(&hit)));
            assert!(!indexed.contains(&miss, &metadata(&miss)));
            assert!(!indexed.contains(&far, &metadata(&far)));
        }
    }

    #[test]
    fn index_matches_only_unchanged_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, b"x").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let indexed = |modified| IndexedContent {
            matches: HashMap::from([(path.clone(), modified)]),
        };
        let now = metadata.mtime();
        assert!(indexed(now).contains(&path, &metadata));
        // Changed since it was indexed.
        assert!(!indexed(now - 1).contains(&path, &metadata));
        // Other files are not known.
        let other = dir.path().join("b.txt");
        fs::write(&other, b"x").unwrap();
        assert!(!indexed(now).contains(&other, &fs::metadata(&other).unwrap()));
    }

    #[test]
    fn unavailable_index_gives_no_answers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("a.odt");
        fs::write(&path, b"x").unwrap();
        let files = vec![StubFile::current(&path, "quarterly budget")];
        let cancelled = AtomicBool::new(false);
        let ask = |address: &str| {
            let start = Instant::now();
            let indexed = query(Some(address), root, &["budget"], &cancelled);
            assert!(start.elapsed() < Duration::from_secs(10));
            indexed
        };

        // No bus at all.
        let missing = format!("unix:path={}", root.join("no-bus").display());
        assert!(ask(&missing).is_empty());
        // A bus where LocalSearch is not running.
        let bus = TestBus::start();
        assert!(ask(&bus.address).is_empty());
        // A service that fails or answers nonsense.
        for behavior in [Behavior::Fails, Behavior::Garbage] {
            let _service = serve(
                &bus,
                StubIndex {
                    files: files.clone(),
                    behavior,
                    roots: Default::default(),
                },
            );
            assert!(ask(&bus.address).is_empty());
        }
    }

    /// Asks a real TinySPARQL endpoint, the library LocalSearch serves its
    /// index with, holding what LocalSearch records for a disposable folder.
    /// Needs `tinysparql`: `cargo test real_tinysparql -- --ignored`.
    #[test]
    #[ignore = "needs the tinysparql command"]
    fn real_tinysparql_endpoint_answers() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("in side");
        fs::create_dir_all(inside.join("deep")).unwrap();
        fs::create_dir_all(dir.path().join("in side-not")).unwrap();
        let put = |name: &str| {
            let path = dir.path().join(name);
            fs::write(&path, b"x").unwrap();
            path
        };
        let hit = put("in side/deep/hit #1.odt");
        let miss = put("in side/miss.odt");
        let unextracted = put("in side/new.odt");
        let far = put("in side-not/far.odt");
        let mut update = String::from("INSERT DATA {");
        for (i, (path, text, extracted)) in [
            (&hit, "The QUARTERLY Budget", true),
            (&miss, "Holiday plans", true),
            (&unextracted, "quarterly budget", false),
            (&far, "quarterly budget", true),
        ]
        .into_iter()
        .enumerate()
        {
            let file = StubFile::current(path, text);
            let url = directory_uri(path).unwrap();
            let url = url.trim_end_matches('/');
            let hash = if extracted {
                "; tracker:extractorHash \"h\""
            } else {
                ""
            };
            update.push_str(&format!(
                " GRAPH tracker:FileSystem {{ <{url}> a nfo:FileDataObject ; nie:url \"{url}\" ; \
                 nfo:fileLastModified \"{}\" {hash} . }} \
                 GRAPH tracker:Documents {{ <urn:test:{i}> a nfo:Document ; \
                 nie:isStoredAs <{url}> ; nie:plainTextContent \"{text}\" . }}",
                file.modified
            ));
        }
        update.push_str(" }");

        let bus = TestBus::start();
        let mut endpoint = Command::new("tinysparql")
            .args([
                "endpoint",
                "--session",
                "--ontology",
                "nepomuk",
                "--dbus-service",
                SERVICE,
            ])
            .arg("--database")
            .arg(dir.path().join("db"))
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env("GIO_USE_VFS", "local")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("tinysparql is needed for this test");
        let mut inserted = false;
        for _ in 0..100 {
            let status = Command::new("tinysparql")
                .args([
                    "query",
                    "--dbus-service",
                    SERVICE,
                    "--update",
                    "--query",
                    &update,
                ])
                .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
                .env("GIO_USE_VFS", "local")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            if status.success() {
                inserted = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let indexed = query(
            Some(&bus.address),
            &inside,
            &["quarterly budget"],
            &AtomicBool::new(false),
        );
        let _ = endpoint.kill();
        let _ = endpoint.wait();
        assert!(inserted, "the endpoint did not take the data");
        let metadata = |path: &Path| fs::metadata(path).unwrap();
        assert_eq!(indexed.len(), 1);
        assert!(indexed.contains(&hit, &metadata(&hit)));
        assert!(!indexed.contains(&miss, &metadata(&miss)));
        assert!(!indexed.contains(&unextracted, &metadata(&unextracted)));
        assert!(!indexed.contains(&far, &metadata(&far)));
    }

    #[test]
    fn cancelling_stops_waiting_for_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let bus = TestBus::start();
        for behavior in [Behavior::Hangs, Behavior::ClosesThenHangs] {
            let roots = Arc::new(Mutex::new(Vec::new()));
            let _service = serve(
                &bus,
                StubIndex {
                    files: Vec::new(),
                    behavior,
                    roots: roots.clone(),
                },
            );
            let cancelled = AtomicBool::new(false);
            let start = Instant::now();
            let indexed = thread::scope(|scope| {
                scope.spawn(|| {
                    while roots.lock().unwrap().is_empty()
                        && start.elapsed() < Duration::from_secs(5)
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    cancelled.store(true, Ordering::Relaxed);
                });
                query(Some(&bus.address), dir.path(), &["x"], &cancelled)
            });
            assert!(!roots.lock().unwrap().is_empty());
            assert!(indexed.is_empty());
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "stopped after {:?}",
                start.elapsed()
            );
        }
    }
}
