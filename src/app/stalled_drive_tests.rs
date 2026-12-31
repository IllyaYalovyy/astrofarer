//! The window while a drive, such as a network share, has stopped answering.

use super::compress_dialog_tests::app_in;
use super::operation_queue_tests::{next, run, until};
use super::*;
use crate::config::IconSizes;
use crate::operation::reader::throttle::Throttle;
use crate::operation::test_support::SilentDrive;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

fn active_tab(app: &App) -> &Tab {
    app.tab_model.active_data::<Tab>().unwrap()
}

fn go_to(app: &mut App, folder: &Path) -> Task<Message> {
    let location = tab::Message::Location(Location::Path(folder.to_path_buf()));
    app.update(Message::TabMessage(None, location))
}

fn list_items(app: &mut App) {
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    let (_, items) = tab.location.scan(IconSizes::default());
    tab.set_items(items);
}

fn click(app: &mut App, name: &str) {
    let mut items = active_tab(app).items_opt().unwrap().iter();
    let index = items.position(|item| item.name == name);
    assert!(index.is_some(), "no {name}");
    let _ = app.update(Message::TabMessage(None, tab::Message::Click(index)));
}

fn selected(app: &App) -> Vec<&str> {
    let items = active_tab(app).items_opt().unwrap().iter();
    items
        .filter(|item| item.state.selected)
        .map(|item| item.name.as_str())
        .collect()
}

fn copy(from: &Path, to: &Path) -> Operation {
    Operation::Copy {
        paths: vec![from.to_path_buf()],
        to: to.to_path_buf(),
        verify: false,
    }
}

/// Runs `task`, which may have nothing to do.
fn run_any(task: Task<Message>, messages: &UnboundedSender<Message>) {
    run(
        Task::batch([task, Task::done(cosmic::action::none())]),
        messages,
    );
}

/// Opens the New folder dialog for `parent` with `name` typed.
fn type_folder_name(app: &mut App, parent: &Path, name: &str) {
    let page = |name: &str| DialogPage::NewItem {
        parent: parent.to_path_buf(),
        name: name.into(),
        dir: true,
    };
    let _ = app.update(Message::DialogPush(page(""), None));
    let _ = app.update(Message::DialogUpdate(page(name)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_and_a_cancel_are_handled_before_the_drive_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name);
    fs::write(path("source.bin"), vec![7; 1024 * 1024]).unwrap();
    fs::create_dir(path("target")).unwrap();
    fs::create_dir(path("share")).unwrap();
    let mut app = app_in(tmp.path());
    list_items(&mut app);
    let here = active_tab(&app).location.clone();
    let _held = Throttle::holding(&path("source.bin"), 1);
    let id = app.pending_operation_id;
    let (tx, mut messages) = unbounded_channel();
    run(
        app.operation(copy(&path("source.bin"), &path("target"))),
        &tx,
    );
    let controller = app.pending_operations[&id].1.clone();
    until("the copy is under way", || {
        controller.snapshot().bytes_done > 0
    })
    .await;

    // The question to the drive is never put, as if it did not answer
    let _asking = go_to(&mut app, &path("share"));
    assert_eq!(active_tab(&app).location, here);
    click(&mut app, "source.bin");
    assert_eq!(selected(&app), ["source.bin"]);
    let _ = app.update(Message::PendingCancel(id));

    while !app.failed_operations.contains_key(&id) {
        let message = next(&mut messages).await;
        let _ = app.update(message);
    }
    assert_eq!(fs::read_dir(path("target")).unwrap().count(), 0);
    let _ = app.answer();
    assert_eq!(active_tab(&app).location, Location::Path(path("share")));
}

#[tokio::test]
async fn going_elsewhere_gives_up_on_a_silent_drive() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name);
    fs::create_dir(path("share")).unwrap();
    fs::create_dir(path("local")).unwrap();
    let mut app = app_in(tmp.path());

    let _ = go_to(&mut app, &path("share"));
    let share = active_tab(&app).visiting.clone().expect("on its way");
    let _ = go_to(&mut app, &path("local"));
    let _ = app.answer();
    assert_eq!(active_tab(&app).location, Location::Path(path("local")));

    let late = tab::Message::Arrived(share.look_up());
    let _ = app.update(Message::TabMessage(None, late));
    assert_eq!(active_tab(&app).location, Location::Path(path("local")));
}

/// The name of the marked row of the sidebar.
fn marked(app: &App) -> Option<&str> {
    app.nav_model.text(app.nav_model.active())
}

fn click_in_sidebar(app: &mut App, name: &str) {
    let named = |&row: &Entity| app.nav_model.text(row) == Some(name);
    let row = app.nav_model.iter().find(named).expect("pinned");
    let _ = app.on_nav_select(row);
}

#[tokio::test]
async fn the_sidebar_marks_the_folder_shown_however_a_visit_ends() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Start {
        Folder,
        Search,
        Link,
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name);
    let here = path("here");
    // Not trusted, so opening it only asks a question
    let launcher = here.join("tool.desktop");
    fs::create_dir_all(here.join("share")).unwrap();
    fs::create_dir(path("other")).unwrap();
    std::os::unix::fs::symlink(&here, path("link")).unwrap();
    fs::write(&launcher, "[Desktop Entry]\nType=Application\nExec=true").unwrap();
    let begin = |start: Start| {
        let mut app = app_in(&here);
        app.config.favorites = [
            here.clone(),
            here.join("share"),
            launcher.clone(),
            path("other"),
            path("link"),
        ]
        .map(Favorite::Path)
        .into();
        app.config.saved_searches = vec![SavedSearch {
            name: "Reports".into(),
            scope: SearchLocation::Path(here.clone()),
            query: "report".into(),
        }];
        let _ = app.update_nav_model();
        match start {
            Start::Folder => {}
            Start::Search => {
                let _ = app.update(Message::SearchInput("tool".into()));
            }
            Start::Link => {
                click_in_sidebar(&mut app, "link");
                let _ = app.answer();
            }
        }
        let row = if start == Start::Link { "link" } else { "here" };
        assert_eq!(marked(&app), Some(row), "{start:?}");
        (app, row)
    };
    let send = |app: &mut App, messages: &[tab::Message]| {
        for message in messages {
            let _ = app.update(Message::TabMessage(None, message.clone()));
        }
    };

    let open = [tab::Message::Open(Some(launcher.clone()))];
    let unchanged = [
        tab::Message::EditLocationEnable,
        tab::Message::EditLocationSubmit,
    ];
    let missing = Location::Path(here.join("missing/folder"));
    let dead_end = [
        tab::Message::EditLocation(Some(missing.into())),
        tab::Message::EditLocationSubmit,
    ];
    for start in [Start::Folder, Start::Search, Start::Link] {
        // Nothing is given up
        for action in [open.as_slice(), &unchanged, &dead_end] {
            let (mut app, row) = begin(start);
            send(&mut app, action);
            assert_eq!(marked(&app), Some(row), "{start:?} {action:?}");
            let _ = app.answer();
            assert_eq!(marked(&app), Some(row), "{start:?} {action:?}");
            if start == Start::Search {
                let _ = app.update(Message::SearchClear);
                assert_eq!(marked(&app), Some(row), "{action:?}, search closed");
            }
        }
        let (mut app, row) = begin(start);
        click_in_sidebar(&mut app, row);
        let _ = app.answer();
        assert_eq!(marked(&app), Some(row), "{start:?}");

        // The share is given up
        let back = [tab::Message::GoPrevious];
        let up = [tab::Message::LocationUp];
        let crumb = [tab::Message::Location(Location::Path(here.clone()))];
        for action in [&back, &up, &crumb, open.as_slice(), &dead_end, &[]] {
            let (mut app, _) = begin(start);
            click_in_sidebar(&mut app, "share");
            assert_eq!(marked(&app), Some("share"));
            let silent = active_tab(&app).visiting.clone().expect("on its way");
            if action.is_empty() {
                let _ = app.update(Message::SearchInput("too".into()));
            } else {
                send(&mut app, action);
            }
            let check = |app: &App| {
                let shown = &active_tab(app).location;
                // Going back to a search never marked a row
                let search = start == Start::Search && matches!(shown, Location::Search(..));
                let expected = (!search).then_some("here");
                assert_eq!(marked(app), expected, "{start:?} {action:?}");
                assert_eq!(shown.path_opt(), Some(&here), "{start:?} {action:?}");
            };
            check(&app);
            let _ = app.answer();
            check(&app);
            let late = tab::Message::Arrived(silent.look_up());
            let _ = app.update(Message::TabMessage(None, late));
            check(&app);
        }

        // A newer click takes its place
        for newer in ["other", "Reports"] {
            let (mut app, _) = begin(start);
            click_in_sidebar(&mut app, "share");
            click_in_sidebar(&mut app, newer);
            assert_eq!(marked(&app), Some(newer), "{start:?}");
            let _ = app.answer();
            assert_eq!(marked(&app), Some(newer), "{start:?}");
        }
    }

    let (mut app, _) = begin(Start::Folder);
    click_in_sidebar(&mut app, "share");
    let _ = app.answer();
    assert_eq!(
        active_tab(&app).location,
        Location::Path(here.join("share"))
    );
    assert_eq!(marked(&app), Some("share"));
    let _ = app.update_and_answer(Message::TabMessage(None, tab::Message::GoPrevious));
    assert_eq!(marked(&app), Some("here"));

    let (mut app, _) = begin(Start::Folder);
    click_in_sidebar(&mut app, "tool.desktop");
    let _ = app.answer();
    assert_eq!(marked(&app), Some("tool.desktop"));
}

#[tokio::test]
async fn a_search_that_refreshes_itself_does_not_cancel_the_folder_chosen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name);
    fs::create_dir(path("report")).unwrap();
    fs::create_dir(path("target")).unwrap();
    fs::write(path("note.txt"), "note").unwrap();
    let mut app = app_in(tmp.path());
    let _ = app.update(Message::SearchInput("rep".into()));
    let search = active_tab(&app).location.clone();

    let _ = go_to(&mut app, &path("report"));
    let created = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
        .add_path(path("new.txt"));
    let _ = app.update(Message::NotifyEvents(vec![DebouncedEvent::new(
        created,
        Instant::now(),
    )]));
    let refreshed = active_tab(&app).location.clone();
    assert_ne!(refreshed, search, "the search did not start again");
    let id = app.pending_operation_id;
    let _ = app.operation(copy(&path("note.txt"), &path("target")));
    let _ = app.update(Message::PendingComplete(id, OperationSelection::default()));
    assert_ne!(active_tab(&app).location, refreshed);
    let _ = app.answer();
    assert_eq!(active_tab(&app).location, Location::Path(path("report")));

    // Searching for something else is a choice
    let _ = app.update(Message::SearchInput("rep".into()));
    let _ = go_to(&mut app, &path("target"));
    let _ = app.update(Message::SearchInput("repo".into()));
    let _ = app.answer();
    let shown = &active_tab(&app).location;
    assert!(
        matches!(shown, Location::Search(_, term, ..) if term == "repo"),
        "{shown}"
    );
}

#[tokio::test]
async fn a_name_submitted_before_the_drive_answers_is_used_only_if_it_is_free() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("taken")).unwrap();
    let mut app = app_in(tmp.path());
    for (name, free) in [("taken", false), ("free", true)] {
        type_folder_name(&mut app, tmp.path(), name);
        let _ = app.update(Message::DialogComplete);
        assert!(app.pending_operations.is_empty(), "{name}: not known yet");
        assert!(app.dialog_pages.front().is_some(), "{name}");

        let _queued = app.answer();
        assert_eq!(app.pending_operations.len(), usize::from(free), "{name}");
        assert_eq!(app.dialog_pages.front().is_none(), free, "{name}");
        let _ = app.update(Message::DialogCancel);
    }
}

/// Draws the window with the sidebar, the menus of the sidebar and the open dialog.
fn draw(app: &App) {
    let _ = app.nav_context_menu();
    let views = [
        Some(app.view()),
        app.dialog(),
        app.context_drawer().map(|drawer| drawer.content),
    ];
    let parts = views.into_iter().flatten().chain(app.header_start());
    for part in parts {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(1000.0, 700.0),
            part,
        );
        ui.snapshot(&cosmic::Theme::dark()).expect("draw");
    }
    // In a narrow window it makes room for Details
    let Some(sidebar) = app.nav_bar() else {
        return;
    };
    let size = Size::new(280.0, 700.0);
    let mut sidebar =
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), size, sidebar);
    sidebar.snapshot(&cosmic::Theme::dark()).expect("draw");
}

#[test]
#[ignore = "needs a private mount namespace: unshare -rm cargo test -- --ignored silent_drive"]
fn silent_drive_as_the_open_folder_and_in_the_sidebar_holds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = |name: &str| tmp.path().join(name);
    let share = path("share");
    for name in ["share", "share/folder", "local", "target"] {
        fs::create_dir(path(name)).unwrap();
    }
    fs::write(share.join("report.zip"), "text").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tx, mut messages) = unbounded_channel();
    let mut app = app_in(&share);
    app.config.favorites = vec![Favorite::Path(share.clone()), Favorite::Path(path("local"))];
    let _ = app.update_nav_model();
    list_items(&mut app);

    let drive = SilentDrive::mount(&share, Duration::from_secs(60));
    let start = Instant::now();
    let took = |what: &str| {
        eprintln!("{:>7.1?} {what}", start.elapsed());
        assert!(!drive.gave_up(), "{what} waited for the drive");
    };
    // The drive is asked about everything, by other threads
    let update = |app: &mut App, message: Message| {
        run_any(app.update(message), &tx);
    };

    draw(&app);
    took("drawing the open folder");
    let favorites = app.update_nav_model();
    run_any(favorites, &tx);
    assert!(app.nav_bar().is_some());
    draw(&app);
    took("building the sidebar");
    click(&mut app, "report.zip");
    draw(&app);
    took("selecting a file");
    let index = |app: &App, name: &str| {
        let mut items = active_tab(app).items_opt().unwrap().iter();
        items.position(|item| item.name == name)
    };
    let pressed = tab::Message::RightClick(None, index(&app, "report.zip"));
    update(&mut app, Message::TabMessage(None, pressed));
    draw(&app);
    took("opening the context menu");
    type_folder_name(&mut app, &share, "new");
    draw(&app);
    update(&mut app, Message::DialogComplete);
    draw(&app);
    update(&mut app, Message::DialogCancel);
    took("naming a folder");
    update(&mut app, Message::Rename(None));
    draw(&app);
    update(&mut app, Message::DialogCancel);
    took("renaming");
    update(&mut app, Message::Compress(None));
    draw(&app);
    update(&mut app, Message::DialogCancel);
    took("naming an archive");

    let id = app.pending_operation_id;
    run(
        app.operation(copy(&share.join("report.zip"), &path("target"))),
        &tx,
    );
    let controller = app.pending_operations[&id].1.clone();
    std::thread::sleep(Duration::from_millis(200));
    draw(&app);
    update(&mut app, Message::PendingCancel(id));
    assert!(controller.is_cancelled());
    took("cancelling a copy");
    app.set_show_context(true);
    draw(&app);
    app.set_show_context(false);
    took("showing the details");

    let entity = app.nav_model.iter().find(|&entity| {
        app.nav_model.data::<Location>(entity) == Some(&Location::Path(share.clone()))
    });
    let inside = tab::Message::Location(Location::Path(share.join("folder")));
    update(&mut app, Message::TabMessage(None, inside));
    draw(&app);
    let _ = app.on_nav_select(entity.expect("the share is in the sidebar"));
    update(
        &mut app,
        Message::TabMessage(None, tab::Message::LocationUp),
    );
    draw(&app);
    took("going into the drive");

    let local = tab::Message::Location(Location::Path(path("local")));
    update(&mut app, Message::TabMessage(None, local));
    runtime.block_on(async {
        while active_tab(&app).location != Location::Path(path("local")) {
            let message = next(&mut messages).await;
            let _ = app.update(message);
        }
    });
    draw(&app);
    took("going to a folder of another drive");
}
