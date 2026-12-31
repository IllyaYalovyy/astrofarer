use super::*;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

fn chooser(kind: DialogKind, path: &Path) -> App {
    let (mut app, start) = App::init(
        Core::default(),
        Flags {
            kind,
            path_opt: Some(path.to_path_buf()),
            window_id: window::Id::unique(),
            config_handler: None,
            config: Config::default(),
            state_handler: None,
            state: State::default(),
        },
    );
    app.settle(start);
    app
}

fn create_folder(app: &mut App, name: &str) {
    let _ = app.update(Message::NewFolder);
    let Some(DialogPage::NewFolder { parent, .. }) = app.dialog_pages.front().cloned() else {
        panic!("New Folder prompt not shown: {:?}", app.dialog_pages);
    };
    app.update_and_settle(Message::DialogUpdate(DialogPage::NewFolder {
        parent,
        name: name.to_string(),
    }));
    app.update_and_settle(Message::DialogComplete);
}

#[test]
fn open_choosers_create_and_enter_a_new_folder() {
    for kind in [
        DialogKind::OpenFile,
        DialogKind::OpenMultipleFiles,
        DialogKind::OpenFolder,
        DialogKind::OpenMultipleFolders,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = chooser(kind.clone(), dir.path());
        assert_eq!(app.new_folder_parent(), Some(&dir.path().to_path_buf()));

        create_folder(&mut app, "made");

        let made = dir.path().join("made");
        assert!(made.is_dir(), "{kind:?}");
        assert_eq!(app.tab.location, Location::Path(made.clone()), "{kind:?}");
        assert!(app.dialog_pages.is_empty(), "{kind:?}");
        assert!(app.result_opt.is_none(), "{kind:?} closed the chooser");

        // The entered folder can still be chosen or used for more folders
        assert_eq!(app.new_folder_parent(), Some(&made));
        if kind.is_dir() {
            let _ = app.update(Message::Open);
            assert!(
                matches!(&app.result_opt, Some(DialogResult::Open(paths)) if paths == std::slice::from_ref(&made)),
                "{kind:?}: {:?}",
                app.result_opt
            );
        }
    }
}

#[test]
fn read_only_folder_offers_no_new_folder() {
    if rustix::process::geteuid().is_root() {
        // Permission bits do not restrict root
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

    for kind in [
        DialogKind::OpenFolder,
        DialogKind::SaveFile {
            filename: "a.txt".into(),
        },
    ] {
        let mut app = chooser(kind, &locked);
        assert_eq!(app.new_folder_parent(), None);
        let _ = app.update(Message::NewFolder);
        assert!(app.dialog_pages.is_empty());
    }

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(fs::read_dir(&locked).unwrap().count(), 0);
}

#[test]
fn a_late_answer_about_a_folder_that_was_left_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let [slow, shown] = ["slow", "shown"].map(|name| dir.path().join(name));
    fs::create_dir(&shown).unwrap();
    fs::create_dir(&slow).unwrap();
    let mut app = chooser(DialogKind::OpenFile, &slow);
    let go_to = Message::TabMessage(tab::Message::Location(Location::Path(shown.clone())));

    let late = app.rescan_tab(None);
    app.update_and_settle(go_to);
    assert_eq!(app.new_folder_parent(), Some(&shown));
    app.settle(late);
    assert_eq!(app.new_folder_parent(), Some(&shown));
}
