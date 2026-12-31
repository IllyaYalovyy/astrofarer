//! Items whose names are not valid Unicode text are shown with replacement marks, so two of
//! them can look alike; every action must still reach the one that was selected.

use super::compress_dialog_tests::app_in;
use super::*;
use crate::archive;
use crate::config::ContextActionPreset;
use crate::config::IconSizes;
use crate::operation::Controller;
use std::ffi::OsStr;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

const CAFE: &[u8] = b"caf\xe9.txt";
const LOOK_ALIKE: &[u8] = b"caf\xe8.txt";
const FOLDER: &[u8] = b"d\xe9j\xe0";
const SHOWN: &str = "caf\u{fffd}.txt";

struct Window {
    app: App,
    root: PathBuf,
    runtime: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
}

impl Window {
    /// A window on a folder with two files that look alike, a folder and an ordinary file.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for name in [CAFE, LOOK_ALIKE, b"plain.txt"] {
            fs::write(root.join(OsStr::from_bytes(name)), name).unwrap();
        }
        let folder = root.join(OsStr::from_bytes(FOLDER));
        fs::create_dir_all(folder.join("sub")).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let guard = runtime.enter();
        let app = app_in(&root);
        drop(guard);
        let mut window = Self {
            app,
            root,
            runtime,
            _tmp: tmp,
        };
        window.rescan(None);
        window
    }

    fn path(&self, name: &[u8]) -> PathBuf {
        self.root.join(OsStr::from_bytes(name))
    }

    fn send(&mut self, message: Message) -> usize {
        let _runtime = self.runtime.enter();
        self.app.update_and_answer(message).units()
    }

    fn tab(&mut self) -> &mut Tab {
        self.app.tab_model.active_data_mut::<Tab>().unwrap()
    }

    /// Delivers a scan of the folder, as a folder event, Reload or a finished operation does.
    fn rescan(&mut self, selection: Option<Vec<PathBuf>>) {
        let entity = self.app.tab_model.active();
        let location = self.tab().location.clone();
        let (parent, items) = location.scan(IconSizes::default());
        self.send(Message::TabRescan(
            entity, location, parent, items, selection,
        ));
    }

    fn click(&mut self, name: &[u8]) {
        let path = self.path(name);
        let items = self.tab().items_opt().unwrap();
        let i = items
            .iter()
            .position(|item| item.path_opt() == Some(&path))
            .expect("listed");
        for message in [
            tab::Message::Click(Some(i)),
            tab::Message::ClickRelease(Some(i)),
        ] {
            self.send(Message::TabMessage(None, message));
        }
    }

    fn selected(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = self.app.selected_paths(None).collect();
        paths.sort();
        paths
    }

    fn queued(&self) -> &Operation {
        &self.app.pending_operations.values().last().unwrap().0
    }

    fn renamed(&mut self, new_name: Option<&str>) -> (PathBuf, PathBuf) {
        self.send(Message::Rename(None));
        let Some(DialogPage::RenameItem {
            from,
            parent,
            name,
            dir,
        }) = self.app.dialog_pages.front().cloned()
        else {
            panic!("no question for the name");
        };
        assert_eq!(name, SHOWN);
        if let Some(name) = new_name {
            self.send(Message::DialogUpdate(DialogPage::RenameItem {
                from,
                parent,
                name: name.into(),
                dir,
            }));
        }
        self.send(Message::DialogComplete);
        let Operation::Rename { from, to } = self.queued() else {
            panic!("unexpected operation {:?}", self.queued());
        };
        (from.clone(), to.clone())
    }
}

#[test]
fn every_item_is_listed_and_look_alikes_are_acted_on_one_at_a_time() {
    let mut window = Window::new();
    let mut names: Vec<_> = window.tab().items_opt().unwrap().iter().collect();
    names.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<_> = names.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(names, [SHOWN, SHOWN, "d\u{fffd}j\u{fffd}", "plain.txt"]);

    window.send(Message::TabMessage(None, tab::Message::SelectAll));
    let mut all = [CAFE, LOOK_ALIKE, FOLDER, b"plain.txt"].map(|name| window.path(name));
    all.sort();
    assert_eq!(window.selected(), all);

    for name in [CAFE, LOOK_ALIKE] {
        let path = window.path(name);
        window.click(name);
        assert_eq!(window.selected(), std::slice::from_ref(&path));

        // The task that would trash it is not run: the real trash is never touched here
        window.send(Message::Delete(None));
        let Operation::Delete { paths } = window.queued() else {
            panic!("unexpected operation {:?}", window.queued());
        };
        assert_eq!(paths, std::slice::from_ref(&path));

        window.send(Message::Cut(None));
        let ClipboardCache::Files(ClipboardPaste { paths, .. }) = &window.app.clipboard_cache
        else {
            panic!("nothing on the clipboard");
        };
        assert_eq!(paths, std::slice::from_ref(&path));

        window.send(Message::Compress(None));
        let page = window.app.dialog_pages.front();
        let Some(DialogPage::Compress { paths, name, .. }) = page else {
            panic!("no archive dialog");
        };
        assert_eq!(**paths, *std::slice::from_ref(&path));
        assert_eq!(name, "caf\u{fffd}");
        window.send(Message::DialogCancel);

        window.send(Message::OpenWithDialog(None));
        let page = window.app.dialog_pages.front();
        let Some(DialogPage::OpenWith { path: opened, .. }) = page else {
            panic!("no choice of applications");
        };
        assert_eq!(*opened, path);
        window.send(Message::DialogCancel);

        let renamed = window.renamed(Some("café.txt"));
        assert_eq!(renamed, (path.clone(), window.root.join("café.txt")));
        // Confirming the name as shown must not write the marks into it
        assert_eq!(window.renamed(None), (path.clone(), path));
    }
}

#[test]
fn a_look_alike_stays_selected_through_scans_and_is_found_by_typing() {
    let mut window = Window::new();
    for name in [CAFE, LOOK_ALIKE] {
        let path = window.path(name);
        window.click(name);
        window.rescan(None);
        assert_eq!(window.selected(), std::slice::from_ref(&path), "kept");

        window.click(b"plain.txt");
        window.rescan(Some(vec![path.clone()]));
        assert_eq!(window.selected(), [path], "a finished operation's result");
    }

    window.tab().select_none();
    assert!(window.tab().select_by_prefix("caf"));
    let first = window.selected();
    assert!(window.tab().select_by_prefix("c"));
    let mut found = [first, window.selected()].concat();
    found.sort();
    assert_eq!(found, [LOOK_ALIKE, CAFE].map(|name| window.path(name)));
}

#[test]
fn a_tool_gets_the_name_as_it_is_on_the_disk() {
    let mut window = Window::new();
    let out = window.root.join("out");
    let step = format!(
        "sh -c 'printf %%s \"$1\" > \"$0.part\"; mv \"$0.part\" \"$0\"' {} %f",
        { out.display() }
    );
    let mut config = window.app.config.clone();
    config.context_actions = vec![ContextActionPreset {
        name: "Record".into(),
        steps: vec![step],
        ..Default::default()
    }];
    window.send(Message::Config(config));
    window.click(CAFE);
    window.send(Message::TabMessage(None, tab::Message::RunContextAction(0)));
    let written = (0..1000)
        .find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            fs::read(&out).ok()
        })
        .expect("the tool ran");
    assert_eq!(
        PathBuf::from(std::ffi::OsString::from_vec(written)),
        window.path(CAFE)
    );
}

/// The settings store paths as text; one that is not would keep all favorites from being saved.
#[test]
fn the_sidebar_refuses_what_the_settings_cannot_store() {
    let mut window = Window::new();
    let favorites = window.app.config.favorites.clone();
    let folder = window.path(FOLDER);

    window.click(FOLDER);
    assert_eq!(window.send(Message::AddToSidebar(None)), 1, "a message");
    window.send(Message::NavFolderDrop(0, vec![folder.join("sub")]));
    assert_eq!(window.app.config.favorites, favorites);

    // The folders it can store are added all the same
    let plain = window.root.join("kept");
    fs::create_dir(&plain).unwrap();
    window.send(Message::NavFolderDrop(
        0,
        vec![folder.clone(), plain.clone()],
    ));
    let kept = Favorite::Path(plain.clone());
    assert_eq!(window.app.config.favorites.len(), favorites.len() + 1);
    assert!(window.app.config.favorites.contains(&kept));

    // One that is moved into such a folder stays as it was
    let _ = window
        .app
        .update_favorites(&[(plain.clone(), folder.join("kept"))]);
    assert!(window.app.config.favorites.contains(&kept));

    let search = Location::Search(
        SearchLocation::Path(folder),
        "report".into(),
        false,
        Instant::now(),
    );
    window.tab().change_location(&search, None);
    window.send(Message::SaveSearch(None));
    assert!(window.app.dialog_pages.front().is_none());

    assert_eq!(
        not_for_sidebar(&window.path(FOLDER).join("sub")),
        Some(fl!(
            "not-for-sidebar",
            item = "sub",
            name = "d\u{fffd}j\u{fffd}"
        ))
    );
    assert_eq!(not_for_sidebar(&plain), None);
}

#[test]
fn the_path_bar_keeps_the_folder_it_cannot_spell() {
    let mut window = Window::new();
    let folder = Location::Path(window.path(FOLDER)).normalize();
    let sub = Location::Path(window.path(FOLDER).join("sub")).normalize();
    window.tab().change_location(&folder, None);

    window.send(Message::TabMessage(None, tab::Message::EditLocationEnable));
    window.send(Message::TabMessage(None, tab::Message::EditLocationSubmit));
    assert_eq!(window.tab().location, folder);

    let shown = folder.path_opt().unwrap().to_string_lossy().into_owned();
    let edited = folder.with_path_text(&format!("{shown}sub"));
    window.send(Message::TabMessage(
        None,
        tab::Message::EditLocation(Some(edited.into())),
    ));
    window.send(Message::TabMessage(None, tab::Message::EditLocationSubmit));
    assert_eq!(window.tab().location, sub);
}

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const ZIP: &[u8] = include_bytes!("../../samples/archive/fixture.zip");
const TGZ: &[u8] = include_bytes!("../../samples/archive/fixture.tar.gz");

/// The start of an ELF program, or of an AppImage, which is one with a mark inside. Neither
/// can run.
fn program(appimage: bool) -> Vec<u8> {
    let mut program = vec![0; 128];
    program[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    program[16..20].copy_from_slice(&[2, 0, 0x3e, 0]);
    if appimage {
        program[8..11].copy_from_slice(b"AI\x02");
    }
    program
}

fn tar() -> Vec<u8> {
    let mut tar = Vec::new();
    io::Read::read_to_end(&mut flate2::read::GzDecoder::new(TGZ), &mut tar).unwrap();
    tar
}

/// Writes `content` as `r\u{e9}port` with `ending`, once with a readable name and once in Latin-1.
fn twins(root: &Path, ending: &str, content: &[u8]) -> [PathBuf; 2] {
    ["r\u{e9}port".as_bytes(), b"r\xe9port"].map(|stem| {
        let path = root.join(OsStr::from_bytes(&[stem, ending.as_bytes()].concat()));
        fs::write(&path, content).unwrap();
        path
    })
}

#[test]
fn a_file_has_the_type_of_its_readable_twin_and_is_extracted_like_it() {
    let tmp = tempfile::tempdir().unwrap();
    let archives = [
        (".zip", ZIP.to_vec()),
        (".tar.gz", TGZ.to_vec()),
        (".tar.zst", zstd::encode_all(&*tar(), 3).unwrap()),
        #[cfg(feature = "bzip2")]
        (".tar.bz2", {
            let mut bzip = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
            io::Write::write_all(&mut bzip, &tar()).unwrap();
            bzip.finish().unwrap()
        }),
        #[cfg(feature = "lzma-rust2")]
        (".tar.xz", {
            let mut xz = lzma_rust2::XzWriter::new(Vec::new(), Default::default()).unwrap();
            io::Write::write_all(&mut xz, &tar()).unwrap();
            xz.finish().unwrap()
        }),
    ];
    let ole = [&b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"[..], &[0; 504]].concat();
    let others = [
        (".docx", ZIP.to_vec()),
        (".doc", ole),
        (".txt", b"plain text".to_vec()),
        (".pdf", program(false)),
        (".odt", program(true)),
        // Without a known ending the content decides for both
        ("", program(false)),
    ];
    let archives = archives.map(|(ending, content)| (ending, content, true));
    let others = others.map(|(ending, content)| (ending, content, false));

    for (i, (ending, content, archive)) in archives.into_iter().chain(others).enumerate() {
        let root = tmp.path().join(i.to_string());
        fs::create_dir(&root).unwrap();
        let [readable, raw] = twins(&root, ending, &content);
        for remote in [false, true] {
            assert_eq!(
                mime_icon::mime_for_path(&raw, None, remote),
                mime_icon::mime_for_path(&readable, None, remote),
                "{ending}, remote: {remote}"
            );
        }

        let (_, items) = Location::Path(root.clone()).scan(IconSizes::default());
        for item in &items {
            let mime = mime_icon::mime_for_path(&readable, None, false);
            assert_eq!(item.mime, mime, "{ending}");
            let path = item.path_opt().unwrap();
            let metadata = fs::metadata(path).unwrap();
            let file = Some((path.as_path(), &metadata));
            assert_eq!(archive::can_extract(&item.mime, file), archive, "{ending}");
        }
        assert_eq!(items.len(), 2);
        if !archive {
            continue;
        }

        let [tested, _] = [&raw, &readable].map(|path| {
            let out = root.join(if *path == raw { "raw" } else { "readable" });
            fs::create_dir(&out).unwrap();
            archive::extract(path, &out, &root, &None, &Controller::default()).unwrap();
            assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello\n");
            archive::verify(path, &None, &Controller::default()).map_err(|err| err.to_string())
        });
        let mime = mime_icon::mime_for_path(&readable, None, false);
        assert_eq!(tested.is_ok(), archive::can_verify(&mime, None), "{ending}");

        // A copy beside it is still that kind of archive
        let copy = copy_unique_path(&raw, &root);
        let number = format!(" ({} 1){ending}", fl!("copy_noun"));
        let copied = [b"r\xe9port", number.as_bytes()].concat();
        assert_eq!(copy.file_name(), Some(OsStr::from_bytes(&copied)));
    }
}

/// Run through `open_with_scenarios_pass_with_private_xdg_directories`.
#[cfg(feature = "desktop")]
#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_a_file_opens_with_the_application_of_its_readable_twin() {
    use std::os::unix::fs::PermissionsExt;

    let Some(sandbox) = crate::mime_app::test_support::Sandbox::new() else {
        return;
    };
    let script = sandbox.root().join("handler.sh");
    let log = sandbox.root().join("handler.log");
    let line = format!("printf '%s %s\\n' \"$1\" \"$2\" >> '{}'\n", log.display());
    fs::write(&script, line).unwrap();
    for (id, types) in [
        ("viewer", "application/pdf;"),
        ("writer", &format!("{DOCX};")),
        ("archiver", "application/zip;"),
    ] {
        let exec = format!("/bin/sh {} {id} %f", script.display());
        sandbox.install_command(id, &exec, types);
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();

    let dir = sandbox.root().join("old");
    fs::create_dir(&dir).unwrap();
    let mut expected = Vec::new();
    for (ending, content, mode, opener) in [
        (".docx", ZIP.to_vec(), 0o644, "writer"),
        ("-program.pdf", program(false), 0o755, "viewer"),
        ("-not-executable.pdf", program(false), 0o644, "viewer"),
        ("-appimage.pdf", program(true), 0o755, "viewer"),
    ] {
        for path in twins(&dir, ending, &content) {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let path = path.as_os_str().as_bytes().escape_ascii();
            expected.push(format!("{opener} {path}"));
        }
    }
    expected.sort();

    let mut app = app_in(&dir);
    let (_, items) = Location::Path(dir).scan(IconSizes::default());
    let count = items.len();
    app.tab_model
        .active_data_mut::<Tab>()
        .unwrap()
        .set_items(items);
    for i in 0..count {
        let double_click = tab::Message::DoubleClick(Some(i));
        let _ = app.update(Message::TabMessage(None, double_click));
        // The question whether to make a program executable and start it
        assert!(app.dialog_pages.front().is_none());
    }

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut opened = Vec::new();
    while opened.len() < count && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        let log = fs::read(&log).unwrap_or_default();
        opened = log
            .split_inclusive(|&byte| byte == b'\n')
            .map(|line| line.trim_ascii_end().escape_ascii().to_string())
            .collect();
    }
    opened.sort();
    assert_eq!(opened, expected);
}
