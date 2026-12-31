use super::item_location_tests::{chooser, deliver_scan, search_results, selected};
use super::*;
use crate::config::Favorite;
use tokio::runtime::Runtime;

/// A dialog that shows `root` and has `pinned` in its sidebar.
fn dialog(runtime: &Runtime, root: &Path, kind: DialogKind, pinned: &[&Path]) -> App {
    let mut app = chooser(root, kind);
    app.flags.config.favorites = pinned
        .iter()
        .map(|path| Favorite::Path(path.to_path_buf()))
        .collect();
    let favorites = app.update_nav_model();
    app.settle(favorites);
    let scan = app.rescan_tab(None);
    runtime.block_on(deliver_scan(&mut app, scan));
    app
}

fn save_dialog(runtime: &Runtime, root: &Path, pinned: &[&Path]) -> App {
    let kind = DialogKind::SaveFile {
        filename: "new.txt".into(),
    };
    dialog(runtime, root, kind, pinned)
}

fn click_pinned(app: &mut App, path: &Path) {
    let location = Location::Path(path.to_path_buf());
    let entity = app
        .nav_model
        .iter()
        .find(|&entity| app.nav_model.data::<Location>(entity) == Some(&location))
        .unwrap();
    let task = app.on_nav_select(entity);
    app.settle(task);
}

fn click(app: &mut App, path: &Path) {
    let i = row(app, path);
    let _ = app.update(Message::TabMessage(tab::Message::Click(Some(i))));
    let _ = app.update(Message::TabMessage(tab::Message::ClickRelease(Some(i))));
}

/// What the list sends for a double click.
fn double_click(app: &mut App, path: &Path) {
    click(app, path);
    let i = row(app, path);
    let _ = app.update(Message::TabMessage(tab::Message::Click(Some(i))));
    app.update_and_settle(Message::TabMessage(tab::Message::DoubleClick(Some(i))));
}

fn row(app: &App, path: &Path) -> usize {
    let items = app.tab.items_opt().unwrap();
    items
        .iter()
        .position(|item| item.path_opt().is_some_and(|other| other == path))
        .unwrap()
}

fn search(runtime: &Runtime, app: &mut App, term: &str) {
    let _ = app.update(Message::SearchInput(term.into()));
    runtime.block_on(search_results(app));
}

fn name_field(app: &App) -> &str {
    let DialogKind::SaveFile { filename } = &app.flags.kind else {
        panic!("not a Save dialog");
    };
    filename
}

fn returned(app: &App) -> Option<&[PathBuf]> {
    match &app.result_opt {
        Some(DialogResult::Open(paths)) => Some(paths),
        Some(DialogResult::Cancel) => panic!("cancelled"),
        None => None,
    }
}

/// Checks that the question names `path` with its folder, then confirms it.
fn confirm_replacing(app: &mut App, path: &Path) {
    assert_eq!(returned(app), None);
    {
        let question = app.dialog().expect("a question");
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 600.0),
            question,
        );
        let name = path.file_name().unwrap().to_string_lossy();
        let folder = path.parent().unwrap().display().to_string();
        for text in [
            fl!("replace-title", filename = name.as_ref()),
            fl!("item-folder", path = folder),
        ] {
            assert!(ui.find(text.as_str()).is_ok(), "{text}");
        }
    }
    let _ = app.update(Message::DialogComplete);
    assert_eq!(returned(app), Some([path.to_path_buf()].as_slice()));
}

/// A folder with `shown.txt`, `other.txt` and `sub/report.txt`.
fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let report = root.join("sub/report.txt");
    fs::create_dir(root.join("sub")).unwrap();
    for path in [&root.join("shown.txt"), &root.join("other.txt"), &report] {
        fs::write(path, "fixture").unwrap();
    }
    (temp, root, report)
}

#[test]
fn a_pinned_file_is_what_an_open_dialog_returns() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let gone = root.join("gone.txt");
    for kind in [DialogKind::OpenFile, DialogKind::OpenMultipleFiles] {
        for select_first in [false, true] {
            let mut app = dialog(&runtime, &root, kind.clone(), &[&report, &gone]);
            if select_first {
                click(&mut app, &root.join("shown.txt"));
            }
            click_pinned(&mut app, &gone);
            assert_eq!(returned(&app), None);
            click_pinned(&mut app, &report);
            assert_eq!(returned(&app), Some([report.clone()].as_slice()));
        }
    }
}

#[test]
fn a_pinned_file_does_nothing_where_a_folder_is_chosen() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let gone = root.join("gone");
    for kind in [DialogKind::OpenFolder, DialogKind::OpenMultipleFolders] {
        for select_first in [false, true] {
            let mut app = dialog(&runtime, &root, kind.clone(), &[&report, &gone]);
            if select_first {
                click(&mut app, &root.join("sub"));
            }
            let location = app.tab.location.clone();
            for pinned in [&report, &gone] {
                click_pinned(&mut app, pinned);
                assert_eq!(returned(&app), None);
                assert_eq!(app.tab.location, location);
            }
            let _ = app.update(Message::Open);
            let expected = if select_first {
                root.join("sub")
            } else {
                root.clone()
            };
            assert_eq!(returned(&app), Some([expected].as_slice()));
        }
    }
}

#[test]
fn a_pinned_file_fills_in_a_save_dialog_and_waits_for_save() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let mut app = save_dialog(&runtime, &root, &[&report]);
    click_pinned(&mut app, &report);
    assert_eq!(
        app.tab.location,
        Location::Path(root.join("sub")).normalize()
    );
    assert_eq!(name_field(&app), "report.txt");
    assert_eq!(selected(&app), std::slice::from_ref(&report));
    assert_eq!(returned(&app), None);
    assert!(app.dialog_pages.is_empty());

    app.update_and_settle(Message::Save);
    confirm_replacing(&mut app, &report);
}

#[test]
fn saving_over_a_search_result_asks_about_that_file_and_returns_it() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    // With and without a file of the same name in the searched folder
    for same_name in [false, true] {
        for double in [false, true] {
            let (_temp, root, report) = fixture();
            if same_name {
                fs::write(root.join("report.txt"), "fixture").unwrap();
            }
            let mut app = save_dialog(&runtime, &root, &[]);
            search(&runtime, &mut app, "report");
            if double {
                double_click(&mut app, &report);
            } else {
                click(&mut app, &report);
                assert_eq!(returned(&app), None);
                assert!(app.dialog_pages.is_empty());
                app.update_and_settle(Message::Save);
            }
            assert_eq!(name_field(&app), "report.txt");
            confirm_replacing(&mut app, &report);
        }
    }
}

#[test]
fn a_file_whose_name_is_not_unicode_is_returned_and_saved_over_as_itself() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    let [chosen, look_alike] =
        [&b"caf\xe9.txt"[..], b"caf\xe8.txt"].map(|name| root.join(OsStr::from_bytes(name)));
    for path in [&chosen, &look_alike] {
        fs::write(path, "fixture").unwrap();
    }

    let mut app = dialog(&runtime, &root, DialogKind::OpenFile, &[]);
    click(&mut app, &chosen);
    app.update_and_settle(Message::Open);
    assert_eq!(returned(&app), Some([chosen.clone()].as_slice()));

    let mut app = save_dialog(&runtime, &root, &[]);
    click(&mut app, &chosen);
    assert_eq!(name_field(&app), "caf\u{fffd}.txt");
    // Another program changes the folder
    let scan = app.rescan_tab(None);
    runtime.block_on(deliver_scan(&mut app, scan));
    assert_eq!(selected(&app), std::slice::from_ref(&chosen));
    app.update_and_settle(Message::Save);
    confirm_replacing(&mut app, &chosen);
}

#[test]
fn a_pinned_file_of_another_type_is_not_returned() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let pdf = root.join("sub/report.pdf");
    fs::write(&pdf, "fixture").unwrap();
    for kind in [DialogKind::OpenFile, DialogKind::OpenMultipleFiles] {
        let mut app = dialog(&runtime, &root, kind, &[&report, &pdf]);
        app.filters = vec![DialogFilter {
            label: "PDF".into(),
            patterns: vec![DialogFilterPattern::Mime("application/pdf".into())],
        }];
        let scan = app.update(Message::Filter(0));
        runtime.block_on(deliver_scan(&mut app, scan));
        click_pinned(&mut app, &report);
        assert_eq!(returned(&app), None);
        assert_eq!(app.tab.location.path_opt(), Some(&root));
        click_pinned(&mut app, &pdf);
        assert_eq!(returned(&app), Some([pdf.clone()].as_slice()));
    }
}

#[test]
fn a_change_of_type_bars_the_other_files_before_the_folder_is_read_anew() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    let pdf = root.join("report.pdf");
    fs::write(&pdf, "%PDF-1.4").unwrap();
    let text = root.join("shown.txt");
    for (kind, chosen) in [
        (DialogKind::OpenFile, vec![&text]),
        (DialogKind::OpenMultipleFiles, vec![&text, &pdf]),
    ] {
        let mut app = dialog(&runtime, &root, kind, &[]);
        app.filters = vec![DialogFilter {
            label: "PDF".into(),
            patterns: vec![DialogFilterPattern::Mime("application/pdf".into())],
        }];
        let paths = chosen.iter().map(|&path| path.clone()).collect();
        app.tab.select_paths(paths);
        // The scan this asks for is not delivered
        let _scan = app.update(Message::Filter(0));
        let _ = app.update(Message::Open);
        if chosen.contains(&&pdf) {
            assert_eq!(returned(&app), Some([pdf.clone()].as_slice()));
        } else {
            assert_eq!(returned(&app), None);
        }
    }
}

#[test]
fn a_type_filter_shows_a_document_whose_name_is_not_unicode() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    // By its content alone it is a ZIP archive
    let document = root.join(OsStr::from_bytes(b"r\xe9sum\xe9.docx"));
    let content = include_bytes!("../../samples/archive/fixture.zip");
    fs::write(&document, content).unwrap();

    let mut app = chooser(&root, DialogKind::OpenFile);
    let docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    app.filters = vec![DialogFilter {
        label: "Word documents".into(),
        patterns: vec![DialogFilterPattern::Mime(docx.into())],
    }];
    app.filter_selected = Some(0);
    let scan = app.apply_filter();
    runtime.block_on(deliver_scan(&mut app, scan));
    let files = app.tab.items_opt().unwrap().iter();
    let files: Vec<_> = files.filter(|item| !item.metadata.is_dir()).collect();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path_opt(), Some(&document));
}

#[test]
fn a_picked_result_counts_until_the_name_is_typed_or_a_folder_is_shown() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let in_root = root.join("report.txt");

    let mut app = save_dialog(&runtime, &root, &[]);
    search(&runtime, &mut app, "repo");
    click(&mut app, &report);
    search(&runtime, &mut app, "report");
    app.update_and_settle(Message::Save);
    confirm_replacing(&mut app, &report);

    let mut app = save_dialog(&runtime, &root, &[]);
    search(&runtime, &mut app, "report");
    click(&mut app, &report);
    let _ = app.update(Message::Filename("report.txt".into()));
    assert!(selected(&app).is_empty());
    app.update_and_settle(Message::Save);
    assert_eq!(returned(&app), Some([in_root.clone()].as_slice()));

    let mut app = save_dialog(&runtime, &root, &[]);
    search(&runtime, &mut app, "report");
    click(&mut app, &report);
    let scan = app.update(Message::SearchClear);
    runtime.block_on(deliver_scan(&mut app, scan));
    app.update_and_settle(Message::Save);
    assert_eq!(returned(&app), Some([in_root].as_slice()));
}

#[test]
fn replace_returns_the_path_it_asked_about() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    let mut app = save_dialog(&runtime, &root, &[]);
    let _ = app.update(Message::Filename("shown.txt".into()));
    app.update_and_settle(Message::Save);
    let _ = app.update(Message::Filename("other.txt".into()));
    app.tab
        .change_location(&Location::Path(root.join("sub")), None);
    confirm_replacing(&mut app, &root.join("shown.txt"));
}

#[test]
fn double_clicking_a_row_of_a_folder_chooses_it() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    let shown = root.join("shown.txt");
    for kind in [DialogKind::OpenFile, DialogKind::OpenMultipleFiles] {
        let mut app = dialog(&runtime, &root, kind, &[]);
        double_click(&mut app, &shown);
        assert_eq!(returned(&app), Some([shown.clone()].as_slice()));
    }

    let mut app = save_dialog(&runtime, &root, &[]);
    double_click(&mut app, &shown);
    confirm_replacing(&mut app, &shown);
}

#[test]
fn a_file_row_does_nothing_where_a_folder_is_chosen() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _) = fixture();
    let shown = root.join("shown.txt");
    let sub = root.join("sub");
    for kind in [DialogKind::OpenFolder, DialogKind::OpenMultipleFolders] {
        for single_click in [false, true] {
            let mut app = dialog(&runtime, &root, kind.clone(), &[]);
            app.tab.config.single_click = single_click;
            if single_click {
                click(&mut app, &shown);
            } else {
                double_click(&mut app, &shown);
            }
            assert_eq!(returned(&app), None);
            let _ = app.update(Message::Open);
            assert_eq!(returned(&app), Some([root.join("")].as_slice()));
        }

        let mut app = dialog(&runtime, &root, kind, &[]);
        double_click(&mut app, &sub);
        assert_eq!(returned(&app), None);
        assert_eq!(app.tab.location, Location::Path(sub.clone()).normalize());
    }
}

#[test]
fn a_link_to_a_folder_found_by_search_is_a_folder() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, report) = fixture();
    let folder = root.join("target");
    fs::create_dir(&folder).unwrap();
    let (link, file_link) = (root.join("linked"), root.join("linked.txt"));
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    std::os::unix::fs::symlink(&report, &file_link).unwrap();
    let find = |kind: DialogKind, chosen: &[&PathBuf]| {
        let mut app = dialog(&runtime, &root, kind, &[]);
        search(&runtime, &mut app, "linked");
        app.tab
            .select_paths(chosen.iter().copied().cloned().collect());
        assert_eq!(selected(&app).len(), chosen.len());
        app
    };

    let mut app = find(DialogKind::OpenFolder, &[&link]);
    app.update_and_settle(Message::Open);
    assert_eq!(returned(&app), Some([link.clone()].as_slice()));

    let mut app = find(DialogKind::OpenFile, &[&link]);
    app.update_and_settle(Message::Open);
    assert_eq!(returned(&app), None);
    assert_eq!(app.tab.location, Location::Path(folder.clone()));

    let mut app = find(DialogKind::OpenFile, &[]);
    double_click(&mut app, &link);
    assert_eq!(returned(&app), None);
    assert_eq!(app.tab.location, Location::Path(folder.clone()));

    let mut app = find(DialogKind::OpenMultipleFiles, &[&link, &file_link]);
    app.update_and_settle(Message::Open);
    assert_eq!(returned(&app), None);

    let mut app = find(DialogKind::OpenFile, &[&file_link]);
    app.update_and_settle(Message::Open);
    assert_eq!(returned(&app), Some([file_link.clone()].as_slice()));

    // The answer comes after something else was chosen
    let mut app = find(DialogKind::OpenFolder, &[&link]);
    let late = app.update(Message::Open);
    app.tab.select_paths(vec![file_link.clone()]);
    app.settle(late);
    assert_eq!(returned(&app), None);

    // Only a link to a file gives the name to save as
    for (chosen, name) in [(&link, "new.txt"), (&file_link, "linked.txt")] {
        let kind = DialogKind::SaveFile {
            filename: "new.txt".into(),
        };
        let mut app = find(kind, &[]);
        let i = row(&app, chosen);
        app.update_and_settle(Message::TabMessage(tab::Message::Click(Some(i))));
        assert_eq!(name_field(&app), name);
        assert_eq!(selected(&app), std::slice::from_ref(chosen));
        app.update_and_settle(Message::OpenItemLocation);
        assert_eq!(name_field(&app), name);
        assert_eq!(app.tab.location, Location::Path(root.clone()));
    }
}

#[test]
fn a_long_name_without_spaces_wraps_when_save_asks_to_replace() {
    let runtime = Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_temp, root, _report) = fixture();
    let name = "long_".repeat(51);
    let path = root.join(&name);
    fs::write(&path, "fixture").unwrap();
    let kind = DialogKind::SaveFile {
        filename: name.clone(),
    };
    let mut app = dialog(&runtime, &root, kind, &[]);
    app.update_and_settle(Message::Save);
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 600.0),
            app.dialog().expect("a question"),
        );
        let heading = ui
            .find(fl!("replace-title", filename = name.as_str()))
            .unwrap()
            .bounds();
        // 255 characters do not fit in fewer lines of this width
        assert!(heading.height >= 5.0 * 36.0, "{heading:?}");
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the question")
                .matches_image(PathBuf::from(dir).join("save-dialog"))
                .expect("save the rendered question");
        }
    }
    confirm_replacing(&mut app, &path);
}
