//! The file chooser while a drive, such as a network share, has stopped answering.

use super::item_location_tests::{chooser, deliver_scan};
use super::*;
use crate::operation::test_support::SilentDrive;
use std::path::Path;

fn draw(app: &App) {
    let parts = [Some(app.view()), app.dialog(), app.footer()];
    for part in parts.into_iter().flatten() {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(800.0, 600.0),
            part,
        );
        ui.snapshot(&cosmic::Theme::dark()).expect("draw");
    }
}

fn go_to(folder: &Path) -> Message {
    Message::TabMessage(tab::Message::Location(Location::Path(folder.to_path_buf())))
}

#[test]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored silent_drive"]
fn silent_drive_in_a_save_chooser_holds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (share, local) = (tmp.path().join("share"), tmp.path().join("local"));
    fs::create_dir(&share).unwrap();
    fs::create_dir(&local).unwrap();
    fs::write(share.join("report.txt"), "text").unwrap();
    let kind = DialogKind::SaveFile {
        filename: "report.txt".into(),
    };
    let mut app = chooser(&share, kind);
    app.flags.config.favorites = vec![Favorite::Path(share.clone())];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let scan = app.rescan_tab(None);
    runtime.block_on(deliver_scan(&mut app, scan));

    let drive = SilentDrive::mount(&share, time::Duration::from_secs(60));
    let mut asked = vec![app.update_nav_model()];
    draw(&app);
    let page = |name: &str| DialogPage::NewFolder {
        parent: share.clone(),
        name: name.into(),
    };
    app.dialog_pages.push_back(page(""));
    for message in [
        Message::DialogUpdate(page("new")),
        Message::DialogComplete,
        Message::DialogCancel,
        Message::Save,
        go_to(&share.join("folder")),
    ] {
        let what = format!("{message:?}");
        asked.push(app.update(message));
        draw(&app);
        assert!(!drive.gave_up(), "{what} waited for the drive");
    }
    assert!(app.result_opt.is_none(), "saved without an answer");

    app.update_and_settle(go_to(&local));
    assert_eq!(app.tab.location, Location::Path(local));
    assert!(!drive.gave_up());
}
