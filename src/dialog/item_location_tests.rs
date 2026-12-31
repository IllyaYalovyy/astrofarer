use super::*;
use cosmic::iced::advanced::subscription::into_recipes;
use cosmic::iced::futures::StreamExt;
use cosmic::iced::keyboard::key::Code;
use std::path::Path;
use std::time::Duration;

/// Wait for the chooser's actual asynchronous folder scan.
async fn scan_message(app: &mut App, task: Task<Message>) -> Message {
    let visit = app.tab.visiting.clone();
    let arrived = visit.map(|visit| {
        let arrived = tab::Message::Arrived(visit.look_up());
        app.update(Message::TabMessage(arrived))
    });
    let task = Task::batch(arrived.into_iter().chain([task]));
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
pub(super) async fn deliver_scan(app: &mut App, task: Task<Message>) {
    let message = scan_message(app, task).await;
    let _ = app.update(message);
}

/// Run the incremental search subscription until it has delivered all results.
pub(super) async fn search_results(app: &mut App) {
    let streams = into_recipes(app.tab.subscription())
        .into_iter()
        .map(|recipe| recipe.stream(futures::stream::empty().boxed()));
    let mut messages = futures::stream::select_all(streams);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let message = messages.next().await.expect("search message");
            let finished = matches!(message, tab::Message::SearchFinished(..));
            let _ = app.update(Message::TabMessage(message));
            if finished {
                break;
            }
        }
    })
    .await
    .unwrap();
}

pub(super) fn chooser(root: &Path, kind: DialogKind) -> App {
    let config = Config {
        show_recents: false,
        ..Config::default()
    };
    let (mut app, start) = App::init(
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
    );
    app.settle(start);
    app
}

pub(super) fn selected(app: &App) -> Vec<PathBuf> {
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
            app.update_and_settle(Message::Save);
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

fn listed(app: &App) -> Vec<PathBuf> {
    let items = app.tab.items_opt().unwrap().iter();
    let mut paths: Vec<_> = items.filter_map(|item| item.path_opt().cloned()).collect();
    paths.sort();
    paths
}

fn choose_filter(runtime: &tokio::runtime::Runtime, app: &mut App, filter: usize) {
    let task = app.update(Message::Filter(filter));
    runtime.block_on(deliver_scan(app, task));
    runtime.block_on(search_results(app));
}

#[test]
fn item_location_search_offers_only_the_types_of_the_filter() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let folder = root.join("reports");
    fs::create_dir(&folder).unwrap();
    // Older than more text files than a search shows, which must not crowd it out
    let pdf = root.join("report.pdf");
    fs::write(&pdf, "%PDF-1.4").unwrap();
    fs::File::options()
        .write(true)
        .open(&pdf)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    for i in 0..250 {
        fs::write(root.join(format!("report-{i}.txt")), "fixture").unwrap();
    }
    // Found by its contents only
    fs::write(root.join("notes.txt"), "the report").unwrap();

    for pattern in [
        DialogFilterPattern::Mime("application/pdf".into()),
        DialogFilterPattern::Glob("*.pdf".into()),
    ] {
        let mut app = chooser(&root, DialogKind::OpenMultipleFiles);
        app.filters = vec![
            DialogFilter {
                label: "All files".into(),
                patterns: vec![DialogFilterPattern::Glob("*".into())],
            },
            DialogFilter {
                label: "PDF".into(),
                patterns: vec![pattern],
            },
        ];
        let _ = app.update(Message::Filter(1));
        let task = app.update(Message::SearchInput("report".into()));
        runtime.block_on(deliver_scan(&mut app, task));
        runtime.block_on(search_results(&mut app));
        let mut admitted = vec![pdf.clone(), folder.clone()];
        admitted.sort();
        assert_eq!(listed(&app), admitted);

        choose_filter(&runtime, &mut app, 0);
        let all = listed(&app);
        assert_eq!(all.len(), 200);
        assert!(all.iter().any(|path| path.ends_with("report-249.txt")));

        // Results still on the way from before the filter changed are not listed
        let unfiltered = app.tab.location.clone();
        let late = app.tab.items_opt().unwrap().clone();
        app.tab.select_all();
        choose_filter(&runtime, &mut app, 1);
        let _ = app.update(Message::TabMessage(tab::Message::SearchResults(
            unfiltered, late,
        )));
        assert_eq!(listed(&app), admitted);
        let _ = app.update(Message::Open);
        assert_eq!(app.result_opt.as_ref().map(|_| ()), None);

        app.tab.select_paths(vec![pdf.clone()]);
        let task = app.update(shortcut());
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(selected(&app), std::slice::from_ref(&pdf));
        let _ = app.update(Message::Open);
        assert!(
            matches!(&app.result_opt, Some(DialogResult::Open(paths)) if paths == std::slice::from_ref(&pdf))
        );
    }
}

#[test]
fn item_location_search_judges_links_as_the_folder_view_does() {
    use std::os::unix::fs::symlink;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let folder = elsewhere.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let pdf = elsewhere.path().join("file.pdf");
    fs::write(&pdf, "%PDF-1.4").unwrap();
    let text = elsewhere.path().join("file.txt");
    fs::write(&text, "fixture").unwrap();
    let to_folder = root.join("report-folder");
    let to_pdf = root.join("report-linked.pdf");
    let to_text = root.join("report-linked.txt");
    let broken = root.join("report-broken.pdf");
    symlink(&folder, &to_folder).unwrap();
    symlink(&pdf, &to_pdf).unwrap();
    symlink(&text, &to_text).unwrap();
    symlink(elsewhere.path().join("gone"), &broken).unwrap();

    for (pattern, offered) in [
        (
            DialogFilterPattern::Mime("application/pdf".into()),
            vec![&to_folder, &to_pdf],
        ),
        (
            DialogFilterPattern::Glob("*.pdf".into()),
            vec![&broken, &to_folder, &to_pdf],
        ),
    ] {
        let mut app = chooser(&root, DialogKind::OpenFile);
        app.filters = vec![DialogFilter {
            label: "PDF".into(),
            patterns: vec![pattern],
        }];
        let task = app.update(Message::Filter(0));
        runtime.block_on(deliver_scan(&mut app, task));
        let in_folder = listed(&app);
        assert_eq!(in_folder.iter().collect::<Vec<_>>(), offered);

        let task = app.update(Message::SearchInput("report".into()));
        runtime.block_on(deliver_scan(&mut app, task));
        runtime.block_on(search_results(&mut app));
        assert_eq!(listed(&app), in_folder);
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
        app.update_and_settle(Message::Key(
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
        let message = runtime.block_on(scan_message(&mut app, task));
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

/// Draw the chooser's actual list and Details drawer together.
fn details_ui(app: &App) -> iced_test::Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> {
    let drawer = app.context_drawer().expect("Details is open");
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(1100.0, 800.0),
        widget::row::with_children([
            widget::container(app.view()).width(Length::Fill).into(),
            widget::container(drawer.content)
                .width(Length::Fixed(360.0))
                .into(),
        ]),
    )
}

fn details_click(app: &mut App, label: &str) {
    let mut ui = details_ui(app);
    ui.click(label)
        .unwrap_or_else(|err| panic!("missing {label}: {err:?}"));
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(!messages.is_empty(), "click should send a message");
    for message in messages {
        let _ = app.update(message);
    }
}

fn details_render(app: &App, expected: &str, button: &str, name: &str) {
    let mut ui = details_ui(app);
    let size = fl!("item-size", size = expected.to_string());
    assert!(ui.find(size.as_str()).is_ok(), "{size}");
    assert!(ui.find(button).is_ok(), "{button}");
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .unwrap()
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
}

async fn finish_details_count(app: &mut App) {
    let streams = into_recipes(Subscription::batch(app.tab.dir_size_subscriptions()))
        .into_iter()
        .map(|recipe| recipe.stream(futures::stream::empty().boxed()));
    let mut messages = futures::stream::select_all(streams);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let message = messages.next().await.unwrap();
            let finished = matches!(message, tab::Message::DirectorySize(..));
            if finished || matches!(message, tab::Message::DirectorySizeProgress(..)) {
                let _ = app.update(Message::TabMessage(message));
            }
            if finished {
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[test]
fn details_search_results_can_be_recounted_in_open_and_save_choosers() {
    use crate::item::{DirProgress, DirSize};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    for (name, kind) in [
        ("open", DialogKind::OpenFile),
        (
            "save",
            DialogKind::SaveFile {
                filename: "new.txt".into(),
            },
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let a = root.join("album-a");
        let b = root.join("album-b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(a.join("first"), [0; 1000]).unwrap();
        fs::write(b.join("second"), [0; 2000]).unwrap();

        let mut app = chooser(root, kind);
        let shortcut = || {
            Message::Key(
                Modifiers::CTRL,
                Key::Character(" ".into()),
                Physical::Code(Code::Space),
                None,
            )
        };
        if app.core.window.show_context {
            let _ = app.update(shortcut());
            assert!(!app.core.window.show_context);
        }
        let _ = app.update(shortcut());
        assert!(app.core.window.show_context);
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = new_debouncer(
            Duration::from_millis(50),
            None,
            move |events: notify_debouncer_full::DebounceEventResult| {
                let _ = tx.send(events);
            },
        )
        .unwrap();
        let _ = app.update(Message::NotifyWatcher(WatcherWrapper {
            watcher_opt: Some(watcher),
        }));
        let watched = app.watcher_opt.as_ref().unwrap().ready();
        runtime.block_on(watched);

        let task = app.update(Message::SearchInput("album".into()));
        runtime.block_on(deliver_scan(&mut app, task));
        runtime.block_on(search_results(&mut app));
        let search = app.tab.location.clone();
        assert_eq!(app.tab.items_opt().unwrap().len(), 2);
        details_click(&mut app, "album-a");
        assert_eq!(selected(&app), std::slice::from_ref(&a));
        details_click(&mut app, &fl!("calculate"));
        runtime.block_on(finish_details_count(&mut app));
        let original = DirSize::Directory {
            counted: DirProgress {
                bytes: 1000,
                files: 1,
            },
            partial: false,
        };
        details_render(
            &app,
            &original.label(),
            &fl!("recalculate"),
            &format!("repair1-{name}-counted"),
        );

        let external = a.join("external");
        fs::write(&external, [0; 3000]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let events = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
                .unwrap();
            let events: Vec<_> = events
                .into_iter()
                .filter(|event| !event.kind.is_access())
                .collect();
            let noticed = events.iter().any(|event| event.paths.contains(&external));
            let task = app.update(Message::NotifyEvents(events));
            // A rescan would replace this completed search with an empty list.
            app.settle(task);
            assert_eq!(app.tab.items_opt().unwrap().len(), 2);
            if noticed {
                break;
            }
        }
        assert_eq!(app.tab.location, search);
        assert_eq!(app.tab.items_opt().unwrap().len(), 2);
        assert_eq!(selected(&app), std::slice::from_ref(&a));
        let item = app
            .tab
            .items_opt()
            .unwrap()
            .iter()
            .find(|item| item.path_opt() == Some(&a))
            .unwrap();
        assert_eq!(item.metadata.children_count(), Some(&2));
        details_render(
            &app,
            &fl!("dir-size-not-calculated"),
            &fl!("calculate"),
            &format!("repair1-{name}-invalidated"),
        );
        details_click(&mut app, &fl!("calculate"));
        runtime.block_on(finish_details_count(&mut app));
        let recounted = DirSize::Directory {
            counted: DirProgress {
                bytes: 4000,
                files: 2,
            },
            partial: false,
        };
        details_render(
            &app,
            &recounted.label(),
            &fl!("recalculate"),
            &format!("repair1-{name}-recounted"),
        );
        assert_eq!(selected(&app), [a]);
    }
}

#[test]
fn details_current_folder_count_survives_chooser_filters() {
    use crate::item::{DirProgress, DirSize};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("photo.png"), [0; 1000]).unwrap();
    fs::write(temp.path().join("notes.txt"), [0; 2000]).unwrap();
    let mut app = chooser(temp.path(), DialogKind::OpenFile);
    app.filters = vec![
        DialogFilter {
            label: "All files".into(),
            patterns: vec![DialogFilterPattern::Glob("*".into())],
        },
        DialogFilter {
            label: "Images".into(),
            patterns: vec![DialogFilterPattern::Glob("*.png".into())],
        },
    ];
    let task = app.update(Message::Filter(0));
    runtime.block_on(deliver_scan(&mut app, task));
    if !app.core.window.show_context {
        let _ = app.update(Message::Key(
            Modifiers::CTRL,
            Key::Character(" ".into()),
            Physical::Code(Code::Space),
            None,
        ));
    }
    assert!(selected(&app).is_empty());
    details_click(&mut app, &fl!("calculate"));
    runtime.block_on(finish_details_count(&mut app));
    let original = DirSize::Directory {
        counted: DirProgress {
            bytes: 3000,
            files: 2,
        },
        partial: false,
    };
    for (filter, rows, name) in [(0, 2, "all"), (1, 1, "images"), (0, 2, "all-again")] {
        let task = app.update(Message::Filter(filter));
        runtime.block_on(deliver_scan(&mut app, task));
        assert_eq!(app.tab.items_opt().unwrap().len(), rows);
        assert_eq!(
            app.tab.dir_size(app.tab.parent_item_opt.as_ref().unwrap()),
            Some(&original)
        );
        assert!(app.tab.dir_size_subscriptions().next().is_none());
        details_render(
            &app,
            &original.label(),
            &fl!("recalculate"),
            &format!("chooser-filter-{name}"),
        );
    }
    // A file hidden by Images is still in the raw scan when a metadata update arrives.
    let task = app.update(Message::Filter(1));
    runtime.block_on(deliver_scan(&mut app, task));
    let notes = temp.path().join("notes.txt");
    fs::write(&notes, [0; 4000]).unwrap();
    app.update_and_settle(Message::NotifyEvents(vec![
        notify_debouncer_full::DebouncedEvent::new(
            notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content,
            )))
            .add_path(notes),
            Instant::now(),
        ),
    ]));
    assert!(
        app.tab
            .dir_size(app.tab.parent_item_opt.as_ref().unwrap())
            .is_none()
    );
    details_click(&mut app, &fl!("calculate"));
    runtime.block_on(finish_details_count(&mut app));
    let recounted = DirSize::Directory {
        counted: DirProgress {
            bytes: 5000,
            files: 2,
        },
        partial: false,
    };
    let task = app.update(Message::Filter(0));
    runtime.block_on(deliver_scan(&mut app, task));
    assert_eq!(
        app.tab.dir_size(app.tab.parent_item_opt.as_ref().unwrap()),
        Some(&recounted)
    );
    assert!(app.tab.dir_size_subscriptions().next().is_none());
    details_render(
        &app,
        &recounted.label(),
        &fl!("recalculate"),
        "chooser-filter-recounted",
    );
}
