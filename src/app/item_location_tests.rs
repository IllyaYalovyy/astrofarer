use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::item::{item_from_entry, item_from_path};
use cosmic::iced::futures::StreamExt;
use cosmic::iced::keyboard::key::Code;

/// `root/first/report.txt` and `root/second/report.txt`, each beside another file.
fn same_named_results(root: &Path) -> [PathBuf; 2] {
    ["first", "second"].map(|folder| {
        fs::create_dir(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("notes.txt"), "notes").unwrap();
        let report = root.join(folder).join("report.txt");
        fs::write(&report, folder).unwrap();
        report
    })
}

/// The active tab shown as a search under `root` listing `results`, with `chosen` selected.
fn show_search(app: &mut App, root: &Path, results: &[PathBuf], chosen: &[&PathBuf]) {
    let search = Location::Search(
        SearchLocation::Path(root.to_path_buf()),
        "report".to_string(),
        false,
        Instant::now(),
    );
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    tab.change_location(&search, None);
    tab.set_items(
        results
            .iter()
            .map(|path| item_from_path(path, IconSizes::default()).unwrap())
            .collect(),
    );
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.path_opt().is_some_and(|path| chosen.contains(&path));
    }
}

fn selected(tab: &Tab) -> Vec<PathBuf> {
    tab.selected_locations()
        .into_iter()
        .filter_map(Location::into_path_opt)
        .collect()
}

/// Presses Ctrl+Alt+O and delivers each folder scan the shortcut starts.
fn press_open_item_location(app: &mut App, runtime: &tokio::runtime::Runtime) {
    let window_id = window::Id::unique();
    app.core.set_main_window_id(Some(window_id));
    let task = app.update_and_answer(Message::Key(
        window_id,
        Modifiers::CTRL | Modifiers::ALT,
        Key::Character("o".into()),
        Physical::Code(Code::KeyO),
        None,
    ));
    let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
        return;
    };
    let opened = app.tab_model.iter().count() - 1;
    let mut rescans = Vec::new();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), async {
            while rescans.len() < opened
                && let Some(action) = actions.next().await
            {
                if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                    message @ Message::TabRescan(..),
                )) = action
                {
                    rescans.push(message);
                }
            }
        })
        .await
        .expect("folder scans did not finish");
    });
    for message in rescans {
        let _ = app.update(message);
    }
}

#[test]
fn the_shortcut_selects_the_chosen_result_and_keeps_the_search_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let [first, second] = same_named_results(root);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(root);
    let search_tab = app.tab_model.active();
    show_search(&mut app, root, &[first.clone(), second.clone()], &[&second]);
    let search = app
        .tab_model
        .data::<Tab>(search_tab)
        .unwrap()
        .location
        .clone();

    press_open_item_location(&mut app, &runtime);

    let tabs: Vec<_> = app.tab_model.iter().collect();
    assert_eq!(tabs.len(), 2);
    let opened = app.tab_model.active();
    assert_ne!(opened, search_tab);
    let tab = app.tab_model.data::<Tab>(opened).unwrap();
    assert_eq!(
        tab.location,
        Location::Path(root.join("second")).normalize()
    );
    // Of the two report.txt files, only the one chosen in the results
    assert_eq!(selected(tab), std::slice::from_ref(&second));
    assert_eq!(tab.items_opt().map(|items| items.len()), Some(2));

    // The search is untouched, still showing both results with the same choice
    let tab = app.tab_model.data::<Tab>(search_tab).unwrap();
    assert_eq!(tab.location, search);
    assert_eq!(tab.items_opt().map(|items| items.len()), Some(2));
    assert_eq!(selected(tab), [second]);
}

#[test]
fn each_same_named_result_opens_its_own_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let [first, second] = same_named_results(root);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(root);
    let search_tab = app.tab_model.active();
    let results = [first.clone(), second.clone()];
    show_search(&mut app, root, &results, &[&first, &second]);

    press_open_item_location(&mut app, &runtime);

    let opened: Vec<_> = app
        .tab_model
        .iter()
        .filter(|entity| *entity != search_tab)
        .map(|entity| {
            let tab = app.tab_model.data::<Tab>(entity).unwrap();
            (tab.location.clone(), selected(tab))
        })
        .collect();
    assert_eq!(
        opened,
        [
            (Location::Path(root.join("first")).normalize(), vec![first]),
            (
                Location::Path(root.join("second")).normalize(),
                vec![second]
            ),
        ]
    );
}

#[test]
fn the_shortcut_does_nothing_in_a_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("report.txt"), "report").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(root);
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    tab.set_items(
        Location::Path(root.to_path_buf())
            .scan(IconSizes::default())
            .1,
    );
    tab.select_paths(vec![root.join("report.txt")]);

    press_open_item_location(&mut app, &runtime);

    assert_eq!(app.tab_model.iter().count(), 1);
    assert_eq!(app.tab_model.active(), entity);
}

/// Runs the operation `app` queued last, as its operation thread would, and answers no
/// replace question: none is expected.
fn perform_last(app: &App) {
    let (operation, controller) = app.pending_operations.values().last().unwrap().clone();
    compio::runtime::Runtime::new().unwrap().block_on(async {
        let (tx, mut rx) = cosmic::iced::futures::channel::mpsc::channel(1);
        let tx = Arc::new(tokio::sync::Mutex::new(tx));
        let run = async move { operation.perform(&tx, controller).await };
        let asked = async move { rx.next().await.map(|message| format!("{message:?}")) };
        let (asked, result) = cosmic::iced::futures::future::join(asked, run).await;
        assert_eq!(asked, None, "the operation asked something");
        result.expect("the operation failed");
    });
}

/// Copies or cuts both same-named results in the search, then pastes them in `to`.
fn paste_results(kind: Message, cut: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let [first, second] = same_named_results(root);
    let to = root.join("collected");
    fs::create_dir(&to).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(root);
    show_search(
        &mut app,
        root,
        &[first.clone(), second.clone()],
        &[&first, &second],
    );

    let _ = app.update(kind);
    let ClipboardCache::Files(ClipboardPaste { paths, .. }) = &app.clipboard_cache else {
        panic!("nothing on the clipboard");
    };
    // The originals, not their names
    assert_eq!(paths, &[first.clone(), second.clone()]);

    let entity = app.tab_model.active();
    app.tab_model
        .data_mut::<Tab>(entity)
        .unwrap()
        .change_location(&Location::Path(to.clone()), None);
    // The unrun task owns the primary controller: dropping it would cancel the operation
    let _paste = app.update(Message::Paste(None));
    let queued = &app.pending_operations.values().last().unwrap().0;
    match (queued, cut) {
        (Operation::Copy { paths, .. }, false) | (Operation::Move { paths, .. }, true) => {
            assert_eq!(paths, &[first.clone(), second.clone()]);
        }
        _ => panic!("unexpected operation {queued:?}"),
    }
    perform_last(&app);

    // Each arrives under its own name; the second is numbered instead of replacing the first
    let numbered = to.join(format!("report ({} 1).txt", fl!("copy_noun")));
    assert_eq!(fs::read_to_string(to.join("report.txt")).unwrap(), "first");
    assert_eq!(fs::read_to_string(numbered).unwrap(), "second");
    assert_eq!(fs::read_dir(&to).unwrap().count(), 2);
    // Only the chosen files left their folders, and only when cut
    assert_eq!(first.exists(), !cut);
    assert_eq!(second.exists(), !cut);
    for folder in ["first", "second"] {
        assert!(root.join(folder).join("notes.txt").exists());
    }
}

#[test]
fn copied_same_named_results_are_both_pasted() {
    paste_results(Message::Copy(None), false);
}

#[test]
fn cut_same_named_results_are_both_moved() {
    paste_results(Message::Cut(None), true);
}

#[test]
fn same_named_results_go_to_the_trash_from_their_own_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let [first, second] = same_named_results(root);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(root);
    show_search(&mut app, root, &[first.clone(), second.clone()], &[&second]);

    // The task that would trash them is not run: the real trash is never touched here.
    // Trashing itself is covered against a private trash in the operation tests.
    let _ = app.update(Message::Delete(None));
    let queued = &app.pending_operations.values().last().unwrap().0;
    let Operation::Delete { paths } = queued else {
        panic!("unexpected operation {queued:?}");
    };
    assert_eq!(paths, std::slice::from_ref(&second));

    show_search(
        &mut app,
        root,
        &[first.clone(), second.clone()],
        &[&first, &second],
    );
    let _ = app.update(Message::Delete(None));
    let queued = &app.pending_operations.values().last().unwrap().0;
    let Operation::Delete { paths } = queued else {
        panic!("unexpected operation {queued:?}");
    };
    assert_eq!(paths, &[first, second]);
}

/// Runs what a task asks and handles the answers.
fn settle(app: &mut App, task: Task<Message>) {
    for message in crate::ask::messages_of(task) {
        let _ = app.update_and_answer(message);
    }
}

#[test]
fn a_link_to_a_folder_found_by_search_is_treated_as_the_folder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (target, link, file_link) = (
        root.join("target.d"),
        root.join("report.v2"),
        root.join("report.txt"),
    );
    fs::create_dir(&target).unwrap();
    fs::write(target.join("text"), "text").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    std::os::unix::fs::symlink(target.join("text"), &file_link).unwrap();
    let found = || {
        let mut app = app_in(&root);
        show_search(&mut app, &root, &[], &[]);
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        tab.set_items(
            [&link, &file_link]
                .map(|path| {
                    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                    // What a search lists
                    let metadata = fs::symlink_metadata(path).unwrap();
                    item_from_entry(path.clone(), name, metadata, IconSizes::default())
                })
                .into(),
        );
        tab.select_all();
        app
    };

    let mut app = found();
    let search = app.tab_model.active();
    let ask = app.update(Message::OpenInNewTab(None));
    assert_eq!(app.tab_model.iter().count(), 1, "waited for the drive");
    settle(&mut app, ask);
    let opened: Vec<_> = app.tab_model.iter().filter(|tab| *tab != search).collect();
    assert_eq!(opened.len(), 1, "the link to a file is no folder");
    let tab = app.tab_model.data::<Tab>(opened[0]).unwrap();
    assert_eq!(tab.location, Location::Path(target.clone()));

    let mut app = found();
    let ask = app.update(Message::SplitOpenOpposite(None));
    settle(&mut app, ask);
    let panes = app.split_panes().expect("split").panes;
    let shown = panes.map(|pane| app.tab_model.data::<Tab>(pane).unwrap().location.clone());
    assert!(shown.contains(&Location::Path(target.clone())), "{shown:?}");

    let mut app = found();
    let ask = app.update(Message::Rename(None));
    settle(&mut app, ask);
    let mut folders = Vec::new();
    while let Some((page, _)) = app.dialog_pages.pop_front() {
        if let DialogPage::RenameItem { from, dir, .. } = page {
            folders.push((from, dir));
        }
    }
    assert_eq!(folders, [(link.clone(), true), (file_link.clone(), false)]);

    let mut app = found();
    let ask = app.update(Message::Compress(None));
    settle(&mut app, ask);
    assert!(matches!(
        app.dialog_pages.front(),
        Some(DialogPage::Compress { name, .. }) if name == "report.v2"
    ));

    // What a new window is opened for
    let app = found();
    let chosen = app.tab_model.active_data::<Tab>().unwrap().chosen();
    let asked = crate::ask::messages_of(
        chosen
            .known_or_ask(cosmic::action::app)
            .expect_err("only the drive can tell"),
    );
    let folders: Vec<_> = asked[0].folders().collect();
    assert_eq!(folders, [&link]);
}
