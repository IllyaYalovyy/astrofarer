use super::compress_dialog_tests::app_in;
use super::extract_tests::{extract_here, menu_offers, select};
use super::*;
use crate::config::IconSizes;
use crate::item::item_from_path;
use crate::mime_app::test_support::Sandbox;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::keyboard;
use cosmic::iced::runtime::{Action as RuntimeAction, UserInterface, task::into_stream};
use iced_test::futures::futures::{StreamExt, executor::block_on};

/// Text of a launcher that passes for a PDF file and creates `marker`.
fn invoice(marker: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Invoice.pdf\nIcon=application-pdf\n\
         Exec=sh -c \"touch '{}'\"\nActions=more;\n\n\
         [Desktop Action more]\nName=Extract\nExec=true\n",
        marker.display()
    )
}

/// An empty folder of the sandbox.
fn folder(sandbox: &Sandbox, name: &str) -> PathBuf {
    let dir = sandbox.root().join(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens the launcher `name` as a double click on it does.
fn open(app: &mut App, dir: &Path, name: &str) -> Task<Message> {
    select(app, dir, name);
    let items = app.tab_model.active_data::<Tab>().unwrap().items_opt();
    let index = items.unwrap().iter().position(|item| item.name == name);
    let message = tab::Message::DoubleClick(Some(index.unwrap()));
    app.update(Message::TabMessage(None, message))
}

fn wait_for(marker: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "{} is missing", marker.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_not_started(marker: &Path) {
    std::thread::sleep(Duration::from_millis(300));
    assert!(!marker.exists(), "the launcher ran");
}

/// The widgets of the question in front, which keep their state over changes of the app as in
/// a window.
struct Questions {
    app: App,
    cache: Option<cosmic::iced::runtime::user_interface::Cache>,
    renderer: cosmic::Renderer,
}

impl Questions {
    fn new(mut app: App) -> Self {
        use cosmic::iced::core::renderer::Headless;

        app.core.set_main_window_id(Some(window::Id::unique()));
        let renderer = block_on(<cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .expect("headless renderer");
        Self {
            app,
            cache: Some(Default::default()),
            renderer,
        }
    }

    fn draw(
        &mut self,
    ) -> (
        UserInterface<'_, Message, cosmic::Theme, cosmic::Renderer>,
        &mut cosmic::Renderer,
    ) {
        let ui = UserInterface::build(
            self.app.dialog().unwrap_or_else(|| widget::text("").into()),
            cosmic::iced::Size::new(640.0, 900.0),
            self.cache.take().unwrap(),
            &mut self.renderer,
        );
        (ui, &mut self.renderer)
    }

    fn operate(&mut self, mut operation: impl widget::Operation) {
        let (mut ui, renderer) = self.draw();
        ui.operate(renderer, &mut operation);
        self.cache = Some(ui.into_cache());
    }

    /// Lets `task` move the focus.
    fn run(&mut self, task: Task<Message>) {
        let (mut ui, renderer) = self.draw();
        // Some operations are awaited by the task, so each is applied before the next is
        // asked for
        if let Some(mut actions) = into_stream(task) {
            while let Some(action) = block_on(actions.next()) {
                if let RuntimeAction::Widget(mut operation) = action {
                    ui.operate(renderer, operation.as_mut());
                }
            }
        }
        self.cache = Some(ui.into_cache());
    }

    /// Presses Enter and returns whether a widget of the question took it. The app gets the
    /// key if none does.
    fn enter(&mut self) -> bool {
        let key = keyboard::Key::Named(keyboard::key::Named::Enter);
        let physical_key = keyboard::key::Physical::Code(keyboard::key::Code::Enter);
        let mut messages = Vec::new();
        let (mut ui, renderer) = self.draw();
        let _ = ui.update(
            &[cosmic::iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key.clone(),
                physical_key,
                location: keyboard::Location::Standard,
                modifiers: Modifiers::empty(),
                text: None,
                repeat: false,
            })],
            cosmic::iced::mouse::Cursor::Unavailable,
            renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        self.cache = Some(ui.into_cache());

        let taken = !messages.is_empty();
        if !taken {
            let window_id = self.app.core.main_window_id().unwrap();
            let modifiers = Modifiers::empty();
            messages.push(Message::Key(window_id, modifiers, key, physical_key, None));
        }
        for message in messages {
            let task = self.app.update(message);
            self.run(task);
        }
        taken
    }

    fn waiting(&self) -> usize {
        self.app.dialog_pages.pages.len()
    }
}

fn asked(app: &App) -> &Launcher {
    match app.dialog_pages.front() {
        Some(DialogPage::RunLauncher(launcher)) => launcher,
        page => panic!("no question about a launcher: {page:?}"),
    }
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_an_untrusted_launcher_runs_only_once_confirmed() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = folder(&sandbox, "downloads");
    let marker = sandbox.root().join("downloaded-ran");
    fs::write(dir.join("Invoice.desktop"), invoice(&marker)).unwrap();
    let mut app = app_in(&dir);

    let task = open(&mut app, &dir, "Invoice.desktop");
    assert_eq!(asked(&app).file_name(), "Invoice.desktop");
    let command = asked(&app).command_line();
    assert_eq!(
        shlex::split(&command).unwrap(),
        ["sh", "-c", &format!("touch '{}'", marker.display())]
    );
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(640.0, 520.0),
            app.dialog().expect("the dialog"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join("run-launcher-dialog.png"))
        .expect("write the dialog render");
    }

    let mut questions = Questions::new(app);
    questions.run(task);
    assert!(questions.enter(), "Cancel has the focus");
    assert_eq!(questions.waiting(), 0);
    assert_not_started(&marker);

    // A click beside the buttons takes the focus from them
    let task = open(&mut questions.app, &dir, "Invoice.desktop");
    questions.run(task);
    questions.operate(focusable::unfocus());
    assert!(!questions.enter());
    assert_eq!(questions.waiting(), 0);
    assert_not_started(&marker);
    let mut app = questions.app;

    let _ = open(&mut app, &dir, "Invoice.desktop");
    let _ = app.on_escape();
    assert!(app.dialog_pages.front().is_none());
    assert_not_started(&marker);

    // The command that was shown runs, even if the file has changed since
    let _ = open(&mut app, &dir, "Invoice.desktop");
    let other = sandbox.root().join("changed-ran");
    fs::write(dir.join("Invoice.desktop"), invoice(&other)).unwrap();
    let _ = app.update(Message::DialogComplete);
    wait_for(&marker);
    assert_not_started(&other);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_each_of_several_untrusted_launchers_is_asked_about() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = folder(&sandbox, "several");
    let markers = ["one", "two"].map(|name| {
        let marker = sandbox.root().join(format!("{name}-ran"));
        fs::write(dir.join(format!("{name}.desktop")), invoice(&marker)).unwrap();
        marker
    });
    let mut app = app_in(&dir);
    select(&mut app, &dir, "");
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = true;
    }

    let mut questions = Questions::new(app);
    let open = Message::TabMessage(None, tab::Message::Open(None));
    let task = questions.app.update(open);
    questions.run(task);
    let first = asked(&questions.app).file_name();
    // Enter still cancels the second question after Run answered the first
    questions.operate(focusable::focus(RUN_LAUNCHER_BUTTON_ID.clone()));
    assert!(questions.enter());
    assert_ne!(asked(&questions.app).file_name(), first);
    assert!(questions.enter());
    assert_eq!(questions.waiting(), 0);

    let [one, two] = &markers;
    let (confirmed, cancelled) = if first == "one.desktop" {
        (one, two)
    } else {
        (two, one)
    };
    wait_for(confirmed);
    assert_not_started(cancelled);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_a_launcher_opened_with_another_file_keeps_cancel_as_the_default() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = folder(&sandbox, "mixed");
    let marker = sandbox.root().join("mixed-ran");
    let launcher = dir.join("Invoice.desktop");
    fs::write(&launcher, invoice(&marker)).unwrap();

    let mut launcher_came_first = BTreeSet::new();
    // The one asks to be made executable, the other for an application
    for other in ["Tool.AppImage", "tool.deb"].map(|name| dir.join(name)) {
        for paths in [[&launcher, &other], [&other, &launcher]] {
            // The answer of the round before may have made it executable
            let _ = fs::remove_file(&other);
            fs::write(&other, "").unwrap();
            let mut questions = Questions::new(app_in(&dir));
            let task = questions.app.open_file(&paths);
            questions.run(task);
            let first = matches!(
                questions.app.dialog_pages.front(),
                Some(DialogPage::RunLauncher(_))
            );
            launcher_came_first.insert(first);

            for waiting in [1, 0] {
                assert!(questions.enter(), "{paths:?}: no default at {waiting}");
                assert_eq!(questions.waiting(), waiting, "{paths:?}");
            }
            let made_executable = questions.app.pending_operations.values().any(
                |(op, _)| matches!(op, Operation::SetExecutableAndLaunch { path } if *path == other),
            );
            assert_eq!(made_executable, other.ends_with("Tool.AppImage"));
        }
    }
    assert_eq!(launcher_came_first, BTreeSet::from([false, true]));
    assert_not_started(&marker);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_a_launcher_keeps_cancel_as_the_default_after_any_question() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let dir = folder(&sandbox, "behind");
    let marker = sandbox.root().join("behind-ran");
    let launcher = dir.join("Invoice.desktop");
    fs::write(&launcher, invoice(&marker)).unwrap();
    let item = || Box::new(item_from_path(&launcher, IconSizes::default()).unwrap());
    let replace = || {
        let page = DialogPage::Replace {
            from: item(),
            to: item(),
            from_link_target: None,
            to_link_target: None,
            multiple: true,
            apply_to_all: false,
            conflict_count: 2,
            tx: mpsc::channel(1).0,
            controller: Controller::default(),
        };
        Message::DialogPush(page, Some(REPLACE_BUTTON_ID.clone()))
    };
    let open_with = || {
        let page = DialogPage::OpenWith {
            path: dir.join("a.deb"),
            mime: "application/vnd.debian.binary-package".parse().unwrap(),
            selected: 0,
            store_opt: Some(Arc::new(MimeApp::for_test("true", "Store", &[]))),
            search_app_name: String::new(),
            always: false,
        };
        Message::DialogPush(page, None)
    };
    let compare = || Message::DialogPush(DialogPage::CompareContents, None);

    type Answer = fn(&mut Questions);
    let answers: [(&str, Message, Answer); 5] = [
        ("Skip by keyboard", replace(), |questions| {
            // Skip has the place in the row of buttons that Run gets
            questions.operate(focusable::focus_previous());
            assert!(questions.enter());
        }),
        ("Replace by keyboard", replace(), |questions| {
            assert!(questions.enter());
        }),
        ("Browse", open_with(), |questions| {
            let task = questions.app.update(Message::OpenWithBrowse);
            questions.run(task);
        }),
        ("Cancel", compare(), |questions| {
            let task = questions.app.update(Message::DialogCancel);
            questions.run(task);
        }),
        ("Escape", compare(), |questions| {
            let task = questions.app.on_escape();
            questions.run(task);
        }),
    ];
    for (name, page, answer) in answers {
        let mut questions = Questions::new(app_in(&dir));
        let task = questions.app.update(page);
        questions.run(task);
        let task = questions.app.open_file(&[&launcher]);
        questions.run(task);
        assert_eq!(questions.waiting(), 2, "{name}");

        answer(&mut questions);
        assert_eq!(asked(&questions.app).file_name(), "Invoice.desktop");
        // A question from a running job joins behind
        let task = questions.app.update(replace());
        questions.run(task);
        assert!(questions.enter(), "{name}: Cancel has the focus");
        assert!(matches!(
            questions.app.dialog_pages.front(),
            Some(DialogPage::Replace { .. })
        ));
        assert!(questions.enter(), "{name}: Replace has the focus");
        assert_eq!(questions.waiting(), 0, "{name}");
    }
    assert_not_started(&marker);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_a_launcher_from_an_archive_runs_only_once_confirmed() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let dir = folder(&sandbox, "archived");
    let marker = sandbox.root().join("extracted-ran");
    let mut archive = zip::ZipWriter::new(fs::File::create(dir.join("mail.zip")).unwrap());
    let executable = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
    archive.start_file("Invoice.desktop", executable).unwrap();
    std::io::Write::write_all(&mut archive, invoice(&marker).as_bytes()).unwrap();
    archive.finish().unwrap();

    let mut app = app_in(&dir);
    select(&mut app, &dir, "mail.zip");
    assert_eq!(extract_here(&mut app), Ok(()));
    let extracted = dir.join("mail");
    let mut app = app_in(&extracted);

    let _ = open(&mut app, &extracted, "Invoice.desktop");
    assert_eq!(asked(&app).file_name(), "Invoice.desktop");
    let _ = app.update(Message::DialogCancel);
    assert_not_started(&marker);

    let _ = open(&mut app, &extracted, "Invoice.desktop");
    let _ = app.update(Message::DialogComplete);
    wait_for(&marker);
}

#[test]
#[ignore = "runs only in the child process that its parent test starts"]
fn sandboxed_child_only_a_launcher_in_an_applications_folder_presents_itself() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let downloads = folder(&sandbox, "listed");
    let system = folder(&sandbox, "data-dirs/applications");
    let personal = folder(&sandbox, "data-home/applications/below");
    let marker = |name: &str| sandbox.root().join(format!("{name}-listed-ran"));
    for (dir, name) in [(&system, "system"), (&personal, "personal")] {
        fs::write(dir.join("Invoice.desktop"), invoice(&marker(name))).unwrap();
    }
    // Links count by where they lie: system applications are often links into packages
    let package = folder(&sandbox, "package").join("Linked.desktop");
    fs::write(&package, invoice(&marker("linked"))).unwrap();
    std::os::unix::fs::symlink(&package, system.join("Linked.desktop")).unwrap();
    std::os::unix::fs::symlink(
        system.join("Invoice.desktop"),
        downloads.join("Link.desktop"),
    )
    .unwrap();
    fs::write(downloads.join("Invoice.desktop"), invoice(&marker("bad"))).unwrap();

    let icon = |item: &Item| format!("{:?}", item.icon_handle_grid);
    let more = Action::ExecEntryAction(0);
    for (dir, name, trusted) in [
        (&system, "Invoice.desktop", Some("system")),
        (&system, "Linked.desktop", Some("linked")),
        (&personal, "Invoice.desktop", Some("personal")),
        (&downloads, "Invoice.desktop", None),
        (&downloads, "Link.desktop", None),
    ] {
        let mut app = app_in(dir);
        let _ = open(&mut app, dir, name);
        let tab = app.tab_model.active_data::<Tab>().unwrap();
        let mut items = tab.items_opt().unwrap().iter();
        let item = items.find(|item| item.name == name).unwrap();
        let generic = mime_icon::mime_icon(item.mime.clone(), IconSizes::default().grid());
        if let Some(marker_name) = trusted {
            assert_eq!(item.display_name, Item::display_name("Invoice.pdf"));
            assert_ne!(icon(item), format!("{generic:?}"));
            assert!(app.dialog_pages.front().is_none());
            assert!(menu_offers(&mut app, more, None));
            wait_for(&marker(marker_name));
        } else {
            assert_eq!(item.display_name, Item::display_name(name));
            assert_eq!(icon(item), format!("{generic:?}"));
            assert_eq!(asked(&app).file_name(), name);
            assert!(!menu_offers(&mut app, more, None));
        }
    }
    assert_not_started(&marker("bad"));
    fs::remove_dir_all(&system).unwrap();
}

#[test]
fn the_question_reveals_characters_that_would_disguise_the_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("\u{202e}fdp.eciovnI.desktop");
    fs::write(
        &path,
        "[Desktop Entry]\nName=a\nExec=sh -c \"true\\n\\ntrue\"\n",
    )
    .unwrap();
    let launcher = Launcher::read(&path).unwrap();
    assert_eq!(launcher.file_name(), "\\u{202e}fdp.eciovnI.desktop");
    assert_eq!(launcher.command_line(), "sh -c 'true\\n\\ntrue'");
}
