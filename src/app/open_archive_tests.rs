use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::mime_app::test_support::Sandbox;

const ZIP: &[u8] = include_bytes!("../../samples/archive/fixture.zip");
const TGZ: &[u8] = include_bytes!("../../samples/archive/fixture.tar.gz");
const TYPES: &str = "application/zip;application/gzip;application/x-compressed-tar;";
/// A TGZ is a kind of gzip file, so the handler need not name it.
const HANDLED: &str = "application/zip;application/gzip;";

/// Installs `id`, which logs `label` and the files it is given, and runs through `program`.
fn install(sandbox: &Sandbox, id: &str, program: &Path, label: &str, types: &str) {
    let script = sandbox.root().join("handler.sh");
    // What an earlier scenario launched
    let _ = fs::remove_file(sandbox.root().join("handler.sh.log"));
    fs::write(&script, "printf '%s\\n' \"$*\" >> \"$0.log\"\n").unwrap();
    let exec = format!("{} {} {label} %f", program.display(), script.display());
    sandbox.install_command(id, &exec, types);
}

/// Installs Astrofarer under its own entry and under another name, and makes it the
/// default for the archive types.
fn install_astrofarer(sandbox: &Sandbox) {
    install(sandbox, App::APP_ID, Path::new("/bin/sh"), "self", TYPES);
    let program = sandbox.root().join("astrofarer");
    let _ = fs::remove_file(&program);
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    install(sandbox, "my-files", &program, "renamed", TYPES);
    let mut cache = MimeAppCache::new();
    for mime in TYPES.split_terminator(';') {
        cache.set_default(mime.parse().unwrap(), App::APP_ID.to_string());
    }
}

/// The handlers' log once it has `lines` lines, sorted.
pub(super) fn launches(sandbox: &Sandbox, lines: usize) -> Vec<String> {
    let log = sandbox.root().join("handler.sh.log");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = fs::read_to_string(&log).unwrap_or_default();
        if text.lines().count() >= lines || Instant::now() > deadline {
            let mut launches: Vec<_> = text.lines().map(str::to_string).collect();
            launches.sort();
            return launches;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A folder of archives, shown by a new app.
fn archives(sandbox: &Sandbox, name: &str) -> (PathBuf, App) {
    let dir = sandbox.root().join(name);
    fs::create_dir(&dir).unwrap();
    for (name, bytes) in [("one.zip", ZIP), ("three.tar.gz", TGZ), ("two.zip", ZIP)] {
        fs::write(dir.join(name), bytes).unwrap();
    }
    let mut app = app_in(&dir);
    let (_, mut items) = Location::Path(dir.clone()).scan(IconSizes::default());
    items.sort_by(|a, b| a.name.cmp(&b.name));
    app.tab_model
        .active_data_mut::<Tab>()
        .unwrap()
        .set_items(items);
    (dir, app)
}

fn assert_nothing_extracted(app: &App, dir: &Path) {
    assert!(app.pending_operations.is_empty());
    assert!(app.file_dialog_opt.is_none());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
    assert_eq!(fs::read(dir.join("one.zip")).unwrap(), ZIP);
    assert_eq!(fs::read(dir.join("three.tar.gz")).unwrap(), TGZ);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_opening_archives_launches_their_handler() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    install_astrofarer(&sandbox);
    let sh = Path::new("/bin/sh");
    install(&sandbox, "archiver", sh, "archiver", HANDLED);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (dir, mut app) = archives(&sandbox, "handled");
    let opened = |name: &str| format!("archiver {}", dir.join(name).display());

    let double_click = tab::Message::DoubleClick(Some(1));
    let _ = app.update(Message::TabMessage(None, double_click));
    assert_eq!(launches(&sandbox, 1), [opened("three.tar.gz")]);

    // Enter on a selection of archives, with a handler taking one file at a time
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.name.ends_with(".zip");
    }
    let _ = app.update(Message::TabMessage(None, tab::Message::Open(None)));
    assert_eq!(
        launches(&sandbox, 3),
        [opened("one.zip"), opened("three.tar.gz"), opened("two.zip")]
    );
    assert!(app.dialog_pages.front().is_none());
    assert_nothing_extracted(&app, &dir);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_an_archive_only_astrofarer_claims_asks_for_an_application() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    install_astrofarer(&sandbox);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (dir, mut app) = archives(&sandbox, "unhandled");

    let double_click = tab::Message::DoubleClick(Some(0));
    let _ = app.update(Message::TabMessage(None, double_click));
    let Some(DialogPage::OpenWith { path, mime, .. }) = app.dialog_pages.front() else {
        panic!("no Open With dialog");
    };
    assert_eq!(path, &dir.join("one.zip"));
    let offered = app.mime_app_cache.get_apps_for_mime(mime, true);
    assert!(
        offered
            .iter()
            .all(|(app, _)| app.id != App::APP_ID && app.id != "my-files")
    );
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(640.0, 520.0),
            app.dialog().expect("the dialog"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join("open-archive-without-handler.png"))
        .expect("write the dialog render");
    }

    // Confirming without having chosen anything cannot launch Astrofarer either
    let _ = app.update(Message::DialogComplete);
    assert!(app.dialog_pages.front().is_none());
    std::thread::sleep(Duration::from_millis(200));
    assert!(!sandbox.root().join("handler.sh.log").exists());
    assert_nothing_extracted(&app, &dir);
}
