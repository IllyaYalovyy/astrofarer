use super::compress_dialog_tests::app_in;
use super::open_archive_tests::launches;
use super::*;
use crate::config::IconSizes;
use crate::mime_app::test_support::Sandbox;
use std::os::unix::fs::PermissionsExt;

/// Listed in the order the app shows them.
const PACKAGES: [&str; 4] = ["four.deb", "one.rpm", "three.src.rpm", "two.rpm"];
/// `x-deb` is an old name of the Debian package type.
const TYPES: &str = "application/x-rpm;application/x-deb;";
/// Everything that could install a package, or pick a program for it behind the app's back.
const TRIPWIRES: [&str; 11] = [
    "apt",
    "apt-get",
    "dnf",
    "dpkg",
    "gio",
    "pkcon",
    "pkexec",
    "rpm",
    "rpm-ostree",
    "sudo",
    "xdg-open",
];

/// Installs a handler that logs its own name and the files it is given.
fn install(sandbox: &Sandbox, id: &str, types: &str, categories: &str) {
    let script = sandbox.root().join("handler.sh");
    fs::write(&script, "printf '%s\\n' \"$*\" >> \"$0.log\"\n").unwrap();
    let exec = format!("/bin/sh {} {id} %f", script.display());
    sandbox.install_entry(id, &exec, types, categories);
}

/// An archive tool that shows packages' contents and, as distributions do, is the system's
/// default for them. Astrofarer claims them too. Both sort before "installer".
fn desktop(sandbox: &Sandbox) {
    let _ = fs::remove_file(sandbox.root().join("handler.sh.log"));
    let types = format!("{TYPES}application/x-cpio;application/x-archive;");
    install(sandbox, "archive-tool", &types, "Utility;Archiving;");
    install(sandbox, App::APP_ID, TYPES, "System;FileManager;");
    sandbox.system_list(
        "[Default Applications]\napplication/x-rpm=archive-tool.desktop\n\
             application/x-deb=archive-tool.desktop\n",
    );
}

/// Stands in for the programs in `TRIPWIRES`; each records that it ran.
fn arm(sandbox: &Sandbox) -> PathBuf {
    let bin = sandbox.root().join("bin");
    let tripped = sandbox.root().join("tripped");
    fs::create_dir_all(&bin).unwrap();
    let _ = fs::remove_file(&tripped);
    for name in TRIPWIRES {
        let path = bin.join(name);
        let script = format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n", tripped.display());
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    tripped
}

/// A folder of packages, shown by a new app.
fn packages(sandbox: &Sandbox, name: &str) -> (PathBuf, App) {
    let dir = sandbox.root().join(name);
    fs::create_dir(&dir).unwrap();
    for name in PACKAGES {
        fs::write(dir.join(name), name).unwrap();
    }
    let app = show(&dir);
    (dir, app)
}

fn show(dir: &Path) -> App {
    let mut app = app_in(dir);
    let (_, mut items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
    items.sort_by(|a, b| a.name.cmp(&b.name));
    app.tab_model
        .active_data_mut::<Tab>()
        .unwrap()
        .set_items(items);
    app
}

fn select(app: &mut App, names: &[&str]) {
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = names.contains(&item.name.as_str());
    }
}

fn double_click(app: &mut App, name: &str) {
    let index = PACKAGES.iter().position(|x| *x == name).unwrap();
    let message = tab::Message::DoubleClick(Some(index));
    let _ = app.update(Message::TabMessage(None, message));
}

fn assert_untouched(app: &App, dir: &Path) {
    assert!(app.pending_operations.is_empty());
    assert_eq!(fs::read_dir(dir).unwrap().count(), PACKAGES.len());
    for name in PACKAGES {
        assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
    }
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_opening_packages_hands_them_to_the_installer() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    desktop(&sandbox);
    install(&sandbox, "installer", TYPES, "System;PackageManager;");
    let tripped = arm(&sandbox);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (dir, mut app) = packages(&sandbox, "installable");
    let received = |name: &str| format!("installer {}", dir.join(name).display());

    // Only the package that was double clicked
    double_click(&mut app, "four.deb");
    assert_eq!(launches(&sandbox, 1), [received("four.deb")]);

    // Enter, also the menu's Open, on a selection; the source package has no installer
    // of its own and goes to the one for RPM
    select(&mut app, &["one.rpm", "three.src.rpm", "two.rpm"]);
    let _ = app.update(Message::TabMessage(None, tab::Message::Open(None)));
    let mut expected: Vec<_> = PACKAGES.iter().map(|name| received(name)).collect();
    expected.sort();
    assert_eq!(launches(&sandbox, 4), expected);
    assert!(app.dialog_pages.front().is_none());

    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(launches(&sandbox, 4), expected);
    assert!(!tripped.exists(), "{:?}", fs::read_to_string(&tripped));
    assert_untouched(&app, &dir);
    fs::remove_dir_all(sandbox.root().join("bin")).unwrap();
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_a_package_without_an_installer_asks_for_an_application() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    desktop(&sandbox);
    let tripped = arm(&sandbox);
    let log = sandbox.root().join("handler.sh.log");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (dir, mut app) = packages(&sandbox, "no-installer");

    for name in PACKAGES {
        double_click(&mut app, name);
        let Some(DialogPage::OpenWith { path, mime, .. }) = app.dialog_pages.front() else {
            panic!("no Open With dialog for {name}");
        };
        assert_eq!(path, &dir.join(name));
        let offered = app.mime_app_cache.get_apps_for_mime(mime, true);
        assert!(offered.iter().all(|(app, _)| app.id != App::APP_ID));
        assert!(offered.iter().all(|(app, _)| !app.is_default(mime)));
        if name == "one.rpm"
            && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
        {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(640.0, 520.0),
                app.dialog().expect("the dialog"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join("open-package-without-installer.png"))
            .expect("write the dialog render");
        }
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog_pages.front().is_none());
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log.exists());

    // The user chooses the archive tool in Open With and keeps it for this type
    select(&mut app, &["one.rpm"]);
    let _ = app.update(Message::OpenWithDialog(None));
    let _ = app.update(Message::OpenWithAlways(true));
    for message in ask::messages_of(app.update(Message::DialogComplete)) {
        let _ = app.update(message);
    }
    let chosen = |name: &str| format!("archive-tool {}", dir.join(name).display());
    assert_eq!(launches(&sandbox, 1), [chosen("one.rpm")]);

    // After a restart the choice stands, even once an installer is there
    install(&sandbox, "installer", TYPES, "System;PackageManager;");
    let mut app = show(&dir);
    double_click(&mut app, "two.rpm");
    assert_eq!(
        launches(&sandbox, 2),
        [chosen("one.rpm"), chosen("two.rpm")]
    );
    // It was made for RPM only
    double_click(&mut app, "four.deb");
    let installed = format!("installer {}", dir.join("four.deb").display());
    assert_eq!(
        launches(&sandbox, 3),
        [chosen("one.rpm"), chosen("two.rpm"), installed]
    );
    assert!(app.dialog_pages.front().is_none());

    assert!(!tripped.exists(), "{:?}", fs::read_to_string(&tripped));
    assert_untouched(&app, &dir);
    fs::remove_dir_all(sandbox.root().join("bin")).unwrap();
}
