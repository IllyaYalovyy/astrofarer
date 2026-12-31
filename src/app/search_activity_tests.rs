use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::operation::ControllerState;
use crate::scan::SearchProgress;
use cosmic::iced::mouse::Event as MouseEvent;
use cosmic::iced::{Event, Point, Size};

const PANEL: Size = Size::new(480.0, 640.0);

fn panel(app: &App) -> iced_test::Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> {
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        PANEL,
        app.edit_history(),
    )
}

fn panel_shows(app: &App, text: &str) -> bool {
    panel(app).find(text.to_owned()).is_ok()
}

/// Saves the panel to `KTASK_ARTIFACT_DIR` as `name` when it is set; use
/// `ICED_TEST_BACKEND=tiny-skia`.
fn save_panel(app: &App, name: &str) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        panel(app)
            .snapshot(&cosmic::Theme::dark())
            .expect("render the panel")
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .expect("write the panel render");
    }
}

/// What the first control right of the text `title` sends when clicked.
fn click_right_of(app: &App, title: &str) -> Message {
    let bounds = panel(app)
        .find(title.to_owned())
        .unwrap_or_else(|err| panic!("{title:?} is not in the panel: {err}"))
        .bounds();
    let y = bounds.center_y();
    let mut x = PANEL.width - 1.0;
    while x > bounds.x + bounds.width {
        let mut ui = panel(app);
        let point = Point::new(x, y);
        ui.point_at(point);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
        let _ = ui.simulate(iced_test::simulator::click());
        if let Some(message) = ui.into_messages().next() {
            return message;
        }
        x -= 4.0;
    }
    panic!("nothing right of {title:?} can be clicked");
}

/// A new background tab searching `root` for `term`, marked as running.
fn search_tab(app: &mut App, root: &Path, term: &str) -> (Entity, Arc<SearchProgress>) {
    let location = Location::Search(
        SearchLocation::Path(root.to_path_buf()),
        term.to_string(),
        false,
        Instant::now(),
    );
    let (entity, _) = app.open_tab_entity(location, false, None, widget::Id::unique());
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    let progress = tab.begin_search_for_test();
    (entity, progress)
}

/// The panel's title of a search of `root` for `term`, with the folder as the tab keeps it.
fn title(term: &str, root: &Path) -> String {
    let location = Location::Search(
        SearchLocation::Path(root.to_path_buf()),
        term.to_string(),
        false,
        Instant::now(),
    )
    .normalize();
    let Location::Search(SearchLocation::Path(scope), ..) = location else {
        unreachable!();
    };
    fl!(
        "search-activity",
        term = term,
        scope = scope.display().to_string()
    )
}

#[test]
fn stopping_one_search_in_the_panel_leaves_other_jobs_running() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (first, second, source, target) = (
        dir.join("first"),
        dir.join("second"),
        dir.join("source"),
        dir.join("target"),
    );
    for folder in [&first, &second, &source, &target] {
        fs::create_dir(folder).unwrap();
    }
    fs::write(source.join("file.txt"), "data").unwrap();
    let mut app = app_in(dir);

    // A name search is not listed; content searches are, with scope and progress
    let (_names, _) = search_tab(&mut app, &first, "report");
    let (stopped, stopped_progress) = search_tab(&mut app, &first, "content:budget");
    let (kept, kept_progress) = search_tab(&mut app, &second, "content:\"quarterly budget\"");
    stopped_progress.set(1200, 340);
    kept_progress.set(56, 7);
    // An unrelated copy, waiting to run; dropping its task would cancel it
    let copy = app.pending_operation_id;
    let _copy_task = app.operation(Operation::Copy {
        paths: vec![source.join("file.txt")],
        to: target.clone(),
        verify: false,
    });
    let stopped_title = title("content:budget", &first);
    let kept_title = title("content:\"quarterly budget\"", &second);
    assert!(!panel_shows(&app, &title("report", &first)));
    assert!(panel_shows(&app, &fl!("searches")));
    assert!(panel_shows(&app, &stopped_title));
    assert!(panel_shows(
        &app,
        &fl!(
            "search-activity-progress",
            checked = 1200,
            read = 340,
            found = 0
        )
    ));
    assert!(panel_shows(&app, &kept_title));
    assert!(panel_shows(
        &app,
        &fl!(
            "search-activity-progress",
            checked = 56,
            read = 7,
            found = 0
        )
    ));
    save_panel(&app, "search-activity-panel");

    // Stop on the first search's row stops that search only
    let message = click_right_of(&app, &stopped_title);
    assert!(
        matches!(
            message,
            Message::TabMessage(Some(entity), tab::Message::SearchStop) if entity == stopped
        ),
        "{message:?}"
    );
    let _ = app.update(message);
    assert!(!panel_shows(&app, &stopped_title));
    assert!(panel_shows(&app, &kept_title));
    save_panel(&app, "search-activity-panel-after-stop");

    let tab_of = |entity| app.tab_model.data::<Tab>(entity).unwrap();
    assert!(tab_of(stopped).search_stopped());
    assert!(tab_of(stopped).search_activity().is_none());
    assert!(!tab_of(kept).search_stopped());
    assert!(tab_of(kept).search_activity().is_some());
    let (_, controller) = &app.pending_operations[&copy];
    assert_eq!(controller.state(), ControllerState::Running);

    // A file change in the searched folder and a finished operation on the active tab, which
    // rescan running searches, leave the stopped one as it is
    let stopped_location = tab_of(stopped).location.clone();
    app.tab_model.activate(stopped);
    let created = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
        .add_path(first.join("new.txt"));
    let _ = app.update(Message::NotifyEvents(vec![DebouncedEvent::new(
        created,
        std::time::Instant::now(),
    )]));
    let _ = app.update(Message::PendingComplete(
        copy,
        OperationSelection {
            selected: vec![target.join("file.txt")],
            ..OperationSelection::default()
        },
    ));
    assert!(!app.pending_operations.contains_key(&copy));
    let tab = app.tab_model.data::<Tab>(stopped).unwrap();
    assert_eq!(tab.location, stopped_location, "the search started again");
    assert!(tab.search_stopped());
    assert!(tab.search_activity().is_none());
    assert!(!panel_shows(&app, &stopped_title));
    assert!(tab_shows(tab, &fl!("search-stopped-partial")));

    // Stopping the other one empties the section
    let _ = app.update(Message::TabMessage(Some(kept), tab::Message::SearchStop));
    assert!(!panel_shows(&app, &fl!("searches")));

    // Reload searches again, without the note
    let _ = app.update(Message::TabMessage(Some(stopped), tab::Message::Reload));
    let tab = app.tab_model.data::<Tab>(stopped).unwrap();
    assert_ne!(tab.location, stopped_location);
    assert!(!tab.search_stopped());
    assert!(!tab_shows(tab, &fl!("search-stopped-partial")));
}

/// A search lists its results itself, so the scan of its folder, which a slow drive answers
/// late, must not clear them; and typing on must not ask for that scan again.
#[test]
fn a_late_folder_scan_keeps_the_results_of_a_search() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let report = tmp.path().join("report.txt");
    fs::write(&report, "data").unwrap();
    let mut app = app_in(tmp.path());
    let entity = app.tab_model.active();
    let shown = |app: &App| {
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        (tab.location.clone(), tab.items_opt().map_or(0, Vec::len))
    };

    let _ = app.update(Message::SearchInput("rep".into()));
    let (location, _) = shown(&app);
    let item = crate::item::item_from_path(&report, IconSizes::default()).unwrap();
    let _ = app.update(Message::TabMessage(
        Some(entity),
        tab::Message::SearchResults(location.clone(), vec![item]),
    ));
    let rescan = Message::TabRescan(entity, location.clone(), None, Vec::new(), None);
    let _ = app.update(rescan.clone());
    assert_eq!(shown(&app), (location.clone(), 1));

    let _ = app.update(Message::SearchInput("repo".into()));
    let (refined, results) = shown(&app);
    assert_ne!(refined, location);
    assert_eq!(results, 1);
    let _ = app.update(rescan);
    assert_eq!(shown(&app), (refined, 1));

    // Clearing the search lists the folder, whose scan does fill it
    let _ = app.update(Message::SearchClear);
    assert_eq!(shown(&app).1, 0);
}

/// Whether the view of `tab` shows `text`.
fn tab_shows(tab: &Tab, text: &str) -> bool {
    let key_binds = HashMap::new();
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(900.0, 420.0),
        tab.view(
            &key_binds,
            &Modifiers::empty(),
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    )
    .find(text.to_owned())
    .is_ok()
}

#[test]
fn the_desktop_index_is_asked_only_if_chosen() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    assert!(!app.config.use_desktop_index);
    let found = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        cosmic::iced::Size::new(480.0, 1600.0),
        app.settings(),
    )
    .find("Use the desktop's search index".to_owned())
    .is_ok();
    assert!(found);
    assert!(app.config.search_contents, "on unless turned off");
    let _ = app.update(Message::SetUseDesktopIndex(true));
    assert!(app.config.use_desktop_index);
    let _ = app.update(Message::SetUseDesktopIndex(false));
}

#[test]
fn the_memory_for_searching_can_be_chosen_in_the_settings() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let shows = |app: &App, text: &str| {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(480.0, 1600.0),
            app.settings(),
        )
        .find(text.to_owned())
        .is_ok()
    };
    assert_eq!(app.config.search_memory_mb, 64);
    assert!(shows(&app, "Memory for searching"));

    // Tests running at the same time apply their settings to the same process
    let mut applies = |megabytes: u16| {
        (0..100).any(|_| {
            let _ = app.update(Message::SetSearchMemory(megabytes));
            crate::scan::index_memory_limit() == usize::from(megabytes) << 20
        })
    };
    assert!(applies(128));
    assert!(applies(64));
}

/// Types a search word in the folder `SEARCH_PROBE_DIR` and prints how long the GUI thread
/// was busy with the application's messages. Drawing is not included.
#[test_log::test]
#[ignore = "a measurement of the folder in SEARCH_PROBE_DIR"]
fn probe_typing_a_search() {
    use cosmic::iced::futures::StreamExt;
    use std::time::Duration;

    const PAUSE: Duration = Duration::from_millis(150);
    let root = PathBuf::from(std::env::var_os("SEARCH_PROBE_DIR").expect("SEARCH_PROBE_DIR"));
    let word = std::env::var("SEARCH_PROBE_WORD").unwrap_or_else(|_| "report".into());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let (sender, mut messages) = tokio::sync::mpsc::unbounded_channel();
    let spawn = |task: Task<Message>| {
        let sender = sender.clone();
        if let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) {
            tokio::spawn(async move {
                while let Some(action) = actions.next().await {
                    if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) =
                        action
                    {
                        let _ = sender.send(message);
                    }
                }
            });
        }
    };
    let mut app = app_in(&root);
    if let Ok(megabytes) = std::env::var("SEARCH_PROBE_MEMORY_MB") {
        let megabytes = megabytes.parse().expect("SEARCH_PROBE_MEMORY_MB");
        let _ = app.update(Message::SetSearchMemory(megabytes));
    }
    let entity = app.tab_model.active();
    let mut subscriptions = crate::tab::tests::Subscriptions::new();
    let (mut longest, mut total) = (Duration::ZERO, Duration::ZERO);
    let mut update = |app: &mut App, message| {
        let start = Instant::now();
        let task = app.update(message);
        let subscription = app.tab_model.data::<Tab>(entity).unwrap().subscription();
        let spent = start.elapsed();
        longest = longest.max(spent);
        total += spent;
        spawn(task);
        subscription
    };

    for end in 1..=word.len() {
        let typed = Instant::now();
        let mut first = None;
        let mut next = Some(Message::SearchInput(word[..end].into()));
        loop {
            if let Some(message) = next.take() {
                let finished = matches!(
                    message,
                    Message::TabMessage(_, tab::Message::SearchFinished(..))
                );
                let subscription = update(&mut app, message);
                runtime.block_on(async { subscriptions.track(subscription) });
                let found = app.tab_model.data::<Tab>(entity).unwrap();
                let found = found.items_opt().map_or(0, Vec::len);
                if found > 0 {
                    first.get_or_insert_with(|| typed.elapsed());
                }
                if finished && end == word.len() {
                    eprintln!(
                        "last letter to first result {first:?}, to all {found} {:?}",
                        typed.elapsed()
                    );
                    break;
                }
            }
            let left = if end == word.len() {
                Duration::from_secs(50)
            } else {
                PAUSE
            };
            let left = left.saturating_sub(typed.elapsed());
            let received = runtime.block_on(async {
                tokio::time::timeout(left, async {
                    tokio::select! {
                        message = messages.recv() => message.unwrap(),
                        message = subscriptions.messages.recv() => {
                            Message::TabMessage(Some(entity), message.unwrap())
                        }
                    }
                })
                .await
            });
            match received {
                Ok(message) => next = Some(message),
                Err(_) if end < word.len() => break,
                Err(_) => panic!("the search did not finish"),
            }
        }
    }
    eprintln!("GUI thread busy for {total:?}, at most {longest:?} at once");
}
