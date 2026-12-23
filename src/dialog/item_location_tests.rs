use super::*;
use cosmic::iced::advanced::subscription::into_recipes;
use cosmic::iced::futures::StreamExt;
use cosmic::iced::keyboard::key::Code;
use std::path::Path;
use std::time::Duration;

/// Wait for the chooser's actual asynchronous folder scan.
async fn scan_message(task: Task<Message>) -> Message {
    let mut stream = cosmic::iced::runtime::task::into_stream(task).expect("scan task");
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(action) = stream.next().await {
            if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                message @ Message::TabRescan(..),
            )) = action
            {
                return message;
            }
        }
        panic!("no scan result");
    })
    .await
    .unwrap()
}

/// Apply the chooser's folder scan.
async fn deliver_scan(app: &mut App, task: Task<Message>) {
    let message = scan_message(task).await;
    let _ = app.update(message);
}

/// Run the incremental search subscription until it has delivered all results.
async fn search_results(app: &mut App) {
    let streams = into_recipes(app.tab.subscription())
        .into_iter()
        .map(|recipe| recipe.stream(futures::stream::empty().boxed()));
    let mut messages = futures::stream::select_all(streams);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let message = messages.next().await.expect("search message");
            let finished = matches!(message, tab::Message::SearchReady(true));
            let _ = app.update(Message::TabMessage(message));
            if finished {
                break;
            }
        }
    })
    .await
    .unwrap();
}

fn chooser(root: &Path, kind: DialogKind) -> App {
    let config = Config {
        show_recents: false,
        ..Config::default()
    };
    App::init(
        Core::default(),
        Flags {
            kind,
            path_opt: Some(root.to_path_buf()),
            window_id: window::Id::unique(),
            config_handler: None,
            config,
            state_handler: None,
            state: State::default(),
        },
    )
    .0
}

fn selected(app: &App) -> Vec<PathBuf> {
    app.tab
        .selected_locations()
        .into_iter()
        .filter_map(Location::into_path_opt)
        .collect()
}

fn shortcut() -> Message {
    Message::Key(
        Modifiers::CTRL | Modifiers::ALT,
        Key::Character("o".into()),
        Physical::Code(Code::KeyO),
        None,
    )
}

#[test]
fn item_location_search_menu_and_shortcut_return_full_paths() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let first = root.join("report.txt");
    let also = root.join("report-notes.txt");
    let more = root.join("report-more.txt");
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    let second = sub.join("report.txt");
    let other = root.join("unrelated.txt");
    for path in [&first, &also, &more, &second, &other] {
        fs::write(path, "fixture").unwrap();
    }
    // Search sorts by modification time, so the second folder is displayed last.
    fs::File::open(&second)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    for (menu, kind) in [
        (true, DialogKind::OpenMultipleFiles),
        (false, DialogKind::OpenFile),
        (
            false,
            DialogKind::SaveFile {
                filename: "new.txt".into(),
            },
        ),
    ] {
        let mut app = chooser(root, kind.clone());
        let task = app.update(Message::SearchInput("report".into()));
        runtime.block_on(deliver_scan(&mut app, task));
        runtime.block_on(search_results(&mut app));
        assert_eq!(app.tab.items_opt().unwrap().len(), 4);
        let search = app.tab.location.clone();
        let paths = if menu {
            vec![also.clone(), more.clone(), second.clone()]
        } else {
            vec![first.clone()]
        };
        app.tab.select_paths(paths);
        let task = app.update(if menu {
            Message::TabMessage(tab::Message::ContextAction(Action::OpenItemLocation))
        } else {
            shortcut()
        });
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(
            app.tab.location,
            Location::Path(root.to_owned()).normalize()
        );
        let mut chosen = selected(&app);
        chosen.sort();
        let mut expected = if menu {
            vec![also.clone(), more.clone()]
        } else {
            vec![first.clone()]
        };
        expected.sort();
        assert_eq!(chosen, expected);
        assert!(!app.tab.offers_item_location());
        let _ = app.update(shortcut());
        assert_eq!(selected(&app).len(), expected.len());

        let task = app.update(Message::Key(
            Modifiers::ALT,
            Key::Named(Named::ArrowLeft),
            Physical::Code(Code::ArrowLeft),
            None,
        ));
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(app.tab.location, search);
        runtime.block_on(search_results(&mut app));
        assert_eq!(app.tab.items_opt().unwrap().len(), 4);

        app.tab.select_paths(vec![second.clone()]);
        let task = app.update(shortcut());
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(selected(&app), std::slice::from_ref(&second));
        if kind.save() {
            let _ = app.update(Message::Save(false));
            assert!(matches!(
                app.dialog_pages.front(),
                Some(DialogPage::Replace { .. })
            ));
            let _ = app.update(Message::DialogComplete);
        } else {
            let _ = app.update(Message::Open);
        }
        assert!(
            matches!(&app.result_opt, Some(DialogResult::Open(paths)) if paths == std::slice::from_ref(&second))
        );
    }
}

#[test]
fn item_location_from_recents_uses_the_selected_files_folder() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let report = second.join("report.txt");
    for path in [
        first.join("report.txt"),
        report.clone(),
        second.join("neighbor.txt"),
    ] {
        fs::write(path, "fixture").unwrap();
    }
    for event in [
        Message::TabMessage(tab::Message::ContextAction(Action::OpenItemLocation)),
        shortcut(),
    ] {
        let mut app = chooser(temp.path(), DialogKind::OpenFile);
        app.tab.change_location(&Location::Recents, None);
        // Supply recent files from the disposable fixture instead of the user's XBEL file.
        app.tab.set_items(
            [first.join("report.txt"), report.clone()]
                .iter()
                .map(|path| crate::item::item_from_path(path, app.tab.config.icon_sizes).unwrap())
                .collect(),
        );
        app.tab.select_paths(vec![report.clone()]);
        let task = app.update(event);
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(app.tab.location, Location::Path(second.clone()).normalize());
        assert_eq!(selected(&app), std::slice::from_ref(&report));

        // History navigation requests a fresh Recents scan.
        let _ = app.update(Message::Key(
            Modifiers::ALT,
            Key::Named(Named::ArrowLeft),
            Physical::Code(Code::ArrowLeft),
            None,
        ));
        assert_eq!(app.tab.location, Location::Recents);
    }
}

#[test]
fn item_location_scrolls_the_selected_result_into_view_after_layout() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("long-folder");
    fs::create_dir(&folder).unwrap();
    for i in 0..50 {
        fs::write(folder.join(format!("file-{i:02}.txt")), "").unwrap();
    }
    let result = folder.join("zz-result.txt");
    fs::write(&result, "").unwrap();

    for kind in [
        DialogKind::OpenFile,
        DialogKind::SaveFile {
            filename: "new.txt".into(),
        },
    ] {
        let mut app = chooser(temp.path(), kind);
        app.tab.sort_name = HeadingOptions::Name;
        app.tab.sort_direction = true;
        let task = app.update(Message::SearchInput("zz-result".into()));
        runtime.block_on(deliver_scan(&mut app, task));
        runtime.block_on(search_results(&mut app));
        app.tab.select_paths(vec![result.clone()]);

        let size = Size::new(800.0, 400.0);
        let draw = |app: &App| {
            let _ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                size,
                app.view(),
            );
        };
        draw(&app);

        let task = app.update(shortcut());
        let message = runtime.block_on(scan_message(task));
        let after_scan = app.update(message);
        // The search and destination have cleared and laid out at the same size.
        draw(&app);
        assert_eq!(selected(&app), std::slice::from_ref(&result));
        let rect = app
            .tab
            .items_opt()
            .unwrap()
            .iter()
            .find(|item| item.path_opt() == Some(&result))
            .unwrap()
            .state
            .rect_opt
            .get()
            .unwrap();
        let viewport_height = app.tab.item_view_size_opt.get().unwrap().height;
        assert!(
            rect.y >= viewport_height,
            "fixture must be below the first screen"
        );

        let mut actions = cosmic::iced::runtime::task::into_stream(after_scan).unwrap();
        let reveal = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(action) = actions.next().await {
                    if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                        message @ Message::TabMessage(tab::Message::ScrollToFocused),
                    )) = action
                    {
                        return message;
                    }
                }
                panic!("the folder scan did not schedule a reveal");
            })
            .await
            .unwrap()
        });
        let scroll = app.update(reveal);
        assert!(cosmic::iced::runtime::task::into_stream(scroll).is_some());
        let offset = app.tab.scroll_opt.expect("selected row was scrolled to").y;
        assert!(offset > 0.0);
        assert!(rect.y >= offset && rect.y + rect.height <= offset + viewport_height + 0.5);
    }
}
