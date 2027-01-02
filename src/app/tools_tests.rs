use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::{ContextActionPreset, ContextActionSelection, IconSizes};
use cosmic::iced::mouse::Event as MouseEvent;
use cosmic::iced::{Event, Point, Size};
use std::time::Duration;

type Ui<'a> = iced_test::Simulator<'a, Message, cosmic::Theme, cosmic::Renderer>;

/// The root "Tools" of the menu bar, right of File, Edit, View and Sort.
const TOOLS: Point = Point::new(235.0, 14.0);

fn tool(name: &str, steps: &[&str]) -> ContextActionPreset {
    ContextActionPreset {
        name: name.to_string(),
        steps: steps.iter().map(ToString::to_string).collect(),
        ..Default::default()
    }
}

/// Changes the tools as a saved file does.
fn set_tools(app: &mut App, tools: Vec<ContextActionPreset>) {
    let mut config = app.config.clone();
    config.context_actions = tools;
    let _ = app.update(Message::Config(config));
}

/// Lists `dir` in the active tab with only `names` selected.
fn select(app: &mut App, dir: &Path, names: &[&str]) {
    let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
    let (_, items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
    tab.set_items(items);
    for item in tab.items_opt_mut().into_iter().flatten() {
        item.state.selected = names.contains(&item.name.as_str());
    }
}

fn click(ui: &mut Ui<'_>, at: Point) {
    let moved = || Event::Mouse(MouseEvent::CursorMoved { position: at });
    ui.point_at(at);
    let _ = ui.simulate([moved()]);
    let _ = ui.simulate([moved()]);
    let _ = ui.simulate(iced_test::simulator::click());
    let _ = ui.simulate([moved()]);
}

fn save(ui: &mut Ui<'_>, name: &str) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the window part")
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .expect("write the render");
    }
}

/// Clicks an entry of the Tools menu and applies what it sends. Returns nothing if the entry
/// is off, or else the task it gave the window.
fn click_tool(app: &mut App, row: u8, render: &str) -> Option<Task<Message>> {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(900.0, 900.0),
        widget::row::with_children(app.header_start()),
    );
    click(&mut ui, TOOLS);
    save(&mut ui, render);
    click(
        &mut ui,
        Point::new(TOOLS.x + 30.0, 55.0 + 36.0 * f32::from(row)),
    );
    let messages: Vec<_> = ui
        .into_messages()
        .filter(|message| {
            matches!(
                message,
                Message::TabMessage(_, tab::Message::RunContextAction(_))
            )
        })
        .collect();
    (!messages.is_empty())
        .then(|| Task::batch(messages.into_iter().map(|message| app.update(message))))
}

/// The messages on screen, oldest first. The toaster draws them where the widget search of the
/// tests cannot see them. Without the line breaks.
fn toasts(app: &App) -> Vec<String> {
    let shown = format!("{:?}", app.toasts).replace(['\u{2068}', '\u{2069}'], "");
    let shown = shown.replace("\\u{2068}", "").replace("\\u{2069}", "");
    shown
        .split("message: \"")
        .skip(1)
        .map(|rest| rest.split("\", action: ").next().unwrap())
        .map(|text| text.replace("\\n", "").replace("\\\"", "\""))
        .collect()
}

/// Lets the tool that `task` watches end, and shows what the window is told about it.
fn finish(app: &mut App, task: Option<Task<Message>>) {
    for message in crate::ask::messages_of(task.expect("the tool ran")) {
        let _ = app.update(message);
    }
}

/// What a tool wrote to `path`, which it creates by renaming a finished file.
fn wait_for(path: &Path) -> String {
    for _ in 0..1000 {
        if let Ok(text) = fs::read_to_string(path) {
            return text;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the tool did not write {}", path.display());
}

/// A script that records its folder and arguments in `out`, one per line.
fn recorder(dir: &Path, out: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("record.sh");
    let out = out.display();
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > '{out}.part'\nmv '{out}.part' '{out}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[test]
fn tools_menu_runs_a_tool_on_the_selection_or_the_folder() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let scripts = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    for name in ["a b.txt", "c$HOME.txt"] {
        fs::write(dir.join(name), "").unwrap();
    }
    let out = scripts.path().join("out");
    let script = recorder(scripts.path(), &out);
    let script = script.display();

    let mut app = app_in(&dir);
    let tools = vec![
        tool("Send", &[&format!("{script} --attach=%f")]),
        tool("Pack", &[&format!("{script} --into %d %F")]),
        tool("Folder", &[&format!("{script} %d")]),
    ];
    set_tools(&mut app, tools);
    let shown = dir.display();
    let run = |app: &mut App, row, render| {
        click_tool(app, row, render).map(|_| {
            let text = wait_for(&out);
            fs::remove_file(&out).unwrap();
            text
        })
    };

    select(&mut app, &dir, &["a b.txt"]);
    assert_eq!(
        run(&mut app, 0, "tools-one-file").unwrap(),
        format!("{shown}\n--attach={shown}/a b.txt\n")
    );

    select(&mut app, &dir, &["a b.txt", "c$HOME.txt"]);
    let packed = run(&mut app, 1, "tools-two-files").unwrap();
    let mut packed: Vec<_> = packed.lines().collect();
    packed[3..].sort_unstable();
    assert_eq!(
        packed.join("\n"),
        format!("{shown}\n--into\n{shown}\n{shown}/a b.txt\n{shown}/c$HOME.txt")
    );

    select(&mut app, &dir, &[]);
    assert_eq!(run(&mut app, 0, "tools-no-selection"), None);
    assert_eq!(
        run(&mut app, 2, "tools-no-selection").unwrap(),
        format!("{shown}\n{shown}\n")
    );
}

#[test]
fn a_tool_that_crashes_or_cannot_start_leaves_the_app_running() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("a.txt"), "text").unwrap();
    let ran = dir.join("ran");
    let crash = format!("sh -c 'touch \"$1\"; kill -SEGV $$' sh {}", ran.display());
    let missing = "/nonexistent/tool %f";

    let mut app = app_in(dir);
    let tools = vec![
        tool("Crash", &[&crash]),
        tool("Missing", &[missing]),
        tool("Quote", &["echo 'open %f"]),
        tool("Empty", &[]),
    ];
    set_tools(&mut app, tools);
    select(&mut app, dir, &["a.txt"]);

    app.core.set_main_window_id(Some(window::Id::unique()));

    let crashed = click_tool(&mut app, 0, "tools-failing");
    wait_for(&ran);
    assert!(toasts(&app).is_empty());
    finish(&mut app, crashed);
    for row in 1..4 {
        assert!(click_tool(&mut app, row, "tools-failing").is_some());
    }
    assert_eq!(
        toasts(&app),
        [
            "\"Crash\" failed: sh was stopped by signal 11",
            "Couldn't run \"Missing\": /nonexistent/tool: No such file or directory (os error 2)",
            "Couldn't run \"Quote\": check the quotes in echo 'open %f",
            "\"Empty\" has no steps to run",
        ]
    );

    if std::env::var_os("KTASK_ARTIFACT_DIR").is_some() {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 900.0),
            app.view(),
        );
        save(&mut ui, "tools-cannot-start");
    }
}

/// A tool that ends with an error for files with "bad" in their name.
fn refusing(name: &str) -> ContextActionPreset {
    tool(name, &["sh -c 'case $1 in *bad*) exit 2;; esac' sh %f"])
}

#[test]
fn a_tool_that_ends_with_an_error_is_told_with_the_files_it_failed_for() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let names = ["bad 1", "bad 2", "bad 3", "bad 4", "bad 5", "good"];
    for name in names {
        fs::write(dir.join(name), "").unwrap();
    }
    let mut app = app_in(dir);
    app.core.set_main_window_id(Some(window::Id::unique()));
    let own_session = "sh -c 'set -- $(cat /proc/$$/stat); test $6 = $$'";
    let tools = vec![
        refusing("Encrypt"),
        tool("All", &["sh -c 'exit 3' sh %F"]),
        tool("Folder", &["true", "sh -c 'exit 4' sh %d"]),
        tool("Half", &["false %f", "/nonexistent/tool"]),
        tool("Session", &[own_session]),
    ];
    set_tools(&mut app, tools);

    let mut told = |row, selected: &[&str]| {
        select(&mut app, dir, selected);
        let task = click_tool(&mut app, row, "tools-ending");
        finish(&mut app, task);
        let shown = toasts(&app);
        app.toasts = widget::toaster::Toasts::new(Message::CloseToast);
        shown
    };
    assert!(told(0, &["good"]).is_empty());
    assert_eq!(
        told(0, &["good", "bad 1"]),
        ["\"Encrypt\" failed for \"bad 1\": sh ended with error code 2"]
    );
    let all = told(0, &names);
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(
        all[0].ends_with(" and 2 more: sh ended with error code 2"),
        "{all:?}"
    );
    assert_eq!(
        told(1, &["good", "bad 1"]),
        ["\"All\" failed: sh ended with error code 3"]
    );
    assert_eq!(
        told(2, &["good"]),
        ["\"Folder\" failed: sh ended with error code 4"]
    );
    assert!(told(4, &[]).is_empty());

    // The step that was started is watched although the next one cannot start. The first
    // message goes away by itself, which `finish` waits for.
    assert_eq!(
        told(3, &["good"]),
        ["\"Half\" failed for \"good\": false ended with error code 1"]
    );
}

#[test]
fn long_messages_are_broken_into_lines() {
    use crate::context_action::with_line_breaks;

    for (text, lines) in [
        ("one two", "one two"),
        ("one two three four", "one two \nthree four"),
        ("a verylongfilename.txt", "a \nverylongfi\nlename.txt"),
        ("exactly 10 ten", "exactly 10 \nten"),
        ("報告書の一覧", "報告書の一\n覧"),
    ] {
        assert_eq!(with_line_breaks(text, 10), lines);
    }
}

/// A program that stays open must not hold back that another one has failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_is_told_while_other_commands_go_on() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ended = dir.join("ended");
    let wait = format!(
        "sh -c 'while ! test -e \"$1\"; do sleep 0.01; done; exit 5' sh {}",
        ended.display()
    );
    let mut app = app_in(dir);
    app.core.set_main_window_id(Some(window::Id::unique()));
    set_tools(&mut app, vec![tool("Both", &[&wait, "false"])]);
    let (tx, mut messages) = tokio::sync::mpsc::unbounded_channel();
    super::operation_queue_tests::run(app.start_context_action(0, &[], None), &tx);

    let _ = app.update(super::operation_queue_tests::next(&mut messages).await);
    let first = "\"Both\" failed: false ended with error code 1";
    assert_eq!(toasts(&app), [first]);
    if std::env::var_os("KTASK_ARTIFACT_DIR").is_some() {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 900.0),
            app.view(),
        );
        save(&mut ui, "tools-ended-with-error");
    }

    // Without a window the desktop shows it
    app.core.set_main_window_id(None);
    fs::write(&ended, "").unwrap();
    let _ = app.update(super::operation_queue_tests::next(&mut messages).await);
    assert_eq!(toasts(&app), [first]);
    let shown = LASTING_NOTIFICATIONS.take();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(
        shown[0].replace(['\u{2068}', '\u{2069}'], ""),
        "\"Both\" failed: sh ended with error code 5"
    );
}

#[test]
fn a_placeholder_that_will_not_be_filled_in_is_named_and_nothing_runs() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    fs::write(dir.join("a"), "").unwrap();
    let mut app = app_in(&dir);
    app.core.set_main_window_id(Some(window::Id::unique()));
    select(&mut app, &dir, &["a"]);

    let unknown = "is not a placeholder. For a percent sign, write %%.";
    let list = "is only filled in as a word of its own after the program. \
                For a percent sign, write %%.";
    let twice = |step: &str| {
        format!("%F stands for all selected items, so {step} can't name them a second time.")
    };
    for (step, told) in [
        ("cp --files=%F x", format!("%F in cp --files=%F x {list}")),
        ("sh -c 'ls %U'", format!("%U in sh -c 'ls %U' {list}")),
        ("ls %F.bak", format!("%F in ls %F.bak {list}")),
        ("%F", format!("%F in %F {list}")),
        ("date +%Y", format!("%Y in date +%Y {unknown}")),
        ("echo %k", format!("%k in echo %k {unknown}")),
        ("echo 50%", format!("% in echo 50% {unknown}")),
        ("echo '5% off'", format!("% in echo '5% off' {unknown}")),
        ("%x/run", format!("%x in %x/run {unknown}")),
        ("ls %f %F", twice("ls %f %F")),
        ("ls %F %f", twice("ls %F %f")),
        ("ls %F %F", twice("ls %F %F")),
        ("ls 'a", "check the quotes in ls 'a".to_string()),
    ] {
        // The first step would leave a mark if it ran
        for confirm in [false, true] {
            let preset = ContextActionPreset {
                confirm,
                ..tool("T", &["touch %d/mark", step])
            };
            // So that it can be chosen and tell why, whatever the other step needs
            assert!(preset.matches_selection(0, 0, true), "{step}");
            assert!(preset.matches_selection(0, 0, false), "{step}");
            set_tools(&mut app, vec![preset]);
            let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
            assert_eq!(toasts(&app), [format!("Couldn't run \"T\": {told}")]);
            assert!(app.dialog_pages.front().is_none(), "{step}");
            app.toasts = widget::toaster::Toasts::new(Message::CloseToast);
        }
    }
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(900.0, 900.0),
        {
            set_tools(&mut app, vec![tool("Year", &["date +%Y"])]);
            let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
            app.view()
        },
    );
    save(&mut ui, "tools-unknown-placeholder");
    assert!(!dir.join("mark").exists());
}

#[test]
fn a_refused_folder_tool_can_be_chosen_with_nothing_selected() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let mut app = app_in(&dir);
    app.core.set_main_window_id(Some(window::Id::unique()));
    select(&mut app, &dir, &[]);

    for (step, placeholder) in [
        ("sh -c 'touch note-$(date +%F).md'", "%F"),
        ("sh -c 'touch week-$(date +%U)' sh %d", "%U"),
    ] {
        set_tools(&mut app, vec![tool("Note", &[step])]);
        assert!(
            click_tool(&mut app, 0, "tools-date-menu").is_some(),
            "{step}"
        );
        let told = toasts(&app);
        assert!(
            told[0].starts_with(&format!("Couldn't run \"Note\": {placeholder} in ")),
            "{told:?}"
        );
        app.toasts = widget::toaster::Toasts::new(Message::CloseToast);
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn a_repeated_item_and_the_folder_are_filled_in() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let scripts = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let out = scripts.path().join("out");
    let script = recorder(scripts.path(), &out);
    let path = dir.join("a b");
    fs::write(&path, "").unwrap();

    let step = format!(
        r#"{} --passphrase "" %f.gpg 100%% %d/.gnupg %c %U"#,
        script.display()
    );
    // `%U` beside `%f` is refused, so it gets a step of its own
    let (step, list) = step.rsplit_once(' ').unwrap();
    let mut app = app_in(&dir);
    set_tools(&mut app, vec![tool("Encrypt", &[step])]);
    select(&mut app, &dir, &["a b"]);
    let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
    let (folder, item) = (dir.display(), path.display());
    assert_eq!(
        wait_for(&out),
        format!("{folder}\n--passphrase\n\n{item}.gpg\n100%\n{folder}/.gnupg\nEncrypt\n")
    );

    fs::remove_file(&out).unwrap();
    let all = format!("{} {list}", script.display());
    set_tools(&mut app, vec![tool("All", &[&all])]);
    let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
    assert_eq!(wait_for(&out), format!("{folder}\n{item}\n"));
}

#[test]
fn placeholders_are_filled_in_the_program_and_inside_words() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let scripts = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    fs::write(dir.join("a b"), "").unwrap();
    let out = scripts.path().join("out");
    recorder(&dir, &out);

    let mut app = app_in(&dir);
    set_tools(
        &mut app,
        vec![tool("Build", &["%d/record.sh --in=%f +%%Y %F%%"])],
    );
    select(&mut app, &dir, &["a b"]);
    // `%F` with text after it
    let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
    assert!(!out.exists());

    set_tools(
        &mut app,
        vec![tool("Build", &["%d/record.sh --in=%f +%%Y"])],
    );
    let _ = app.update(Message::TabMessage(None, tab::Message::RunContextAction(0)));
    let shown = dir.display();
    assert_eq!(wait_for(&out), format!("{shown}\n--in={shown}/a b\n+%Y\n"));
}

#[test]
fn a_tool_can_ask_before_it_runs() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let scripts = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let out = scripts.path().join("out");
    let script = recorder(scripts.path(), &out);

    let mut app = app_in(&dir);
    let tools = vec![ContextActionPreset {
        confirm: true,
        ..tool("Folder", &[&format!("{} %d", script.display())])
    }];
    set_tools(&mut app, tools);
    select(&mut app, &dir, &[]);

    assert!(click_tool(&mut app, 0, "tools-confirm-menu").is_some());
    assert!(matches!(
        app.dialog_pages.front(),
        Some(DialogPage::RunContextAction { .. })
    ));
    assert!(!out.exists());
    let _ = app.update(Message::DialogComplete);
    let shown = dir.display();
    assert_eq!(wait_for(&out), format!("{shown}\n{shown}\n"));
}

#[test]
fn tools_are_offered_for_what_they_can_run_on() {
    let on = |selection, step: &str| ContextActionPreset {
        selection,
        ..tool("Tool", &[step])
    };
    use ContextActionSelection::{Any, Files, Folders};

    // Nothing, a file, a folder, and both selected
    let selections = [(0, 0), (1, 0), (1, 1), (2, 1)];
    for (preset, in_folder, expected) in [
        (on(Any, "x %f"), true, [false, true, true, true]),
        (on(Files, "x %F"), true, [false, true, false, false]),
        (on(Folders, "x %f"), true, [false, false, true, false]),
        (on(Any, "x %d"), true, [true; 4]),
        (on(Any, "x %d %f"), true, [false, true, true, true]),
        (on(Any, "x %%f"), true, [true; 4]),
        (on(Any, "x %d %f"), false, [false; 4]),
        (on(Any, "x %f"), false, [false, true, true, true]),
    ] {
        assert_eq!(
            selections.map(|(items, dirs)| preset.matches_selection(items, dirs, in_folder)),
            expected,
            "{preset:?} in a folder: {in_folder}"
        );
    }
}

type UserInterface<'a> =
    cosmic::iced::runtime::UserInterface<'a, Message, cosmic::Theme, cosmic::Renderer>;

/// The menu bar kept over changes of the app, as in a window.
struct Bar {
    window: cosmic::app::cosmic::Cosmic<App>,
    /// The room for the bar in the window
    width: f32,
    cache: Option<cosmic::iced::runtime::user_interface::Cache>,
    renderer: cosmic::Renderer,
}

impl Bar {
    fn new(app: App, width: f32) -> Self {
        use cosmic::iced::core::renderer::Headless;

        let renderer =
            iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(16.0),
                std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
            ))
            .expect("headless renderer");
        Self {
            window: cosmic::app::cosmic::Cosmic::new(app),
            width,
            cache: Some(Default::default()),
            renderer,
        }
    }

    fn set_tools(&mut self, tools: &[ContextActionPreset]) {
        set_tools(&mut self.window.app, tools.to_vec());
    }

    /// The expanded menu roots' actual bounds, which vary with the system font.
    fn roots(&self) -> Vec<cosmic::iced::Rectangle> {
        use cosmic::iced::core::{Layout, layout::Limits, widget::Tree};

        let mut menu = self.window.app.header_start().pop().unwrap();
        let mut tree = Tree::new(&menu);
        let node = menu.as_widget_mut().layout(
            &mut tree,
            &self.renderer,
            &Limits::new(Size::ZERO, Size::new(self.width, 900.0)),
        );
        // The responsive container and its id container each wrap the menu bar.
        Layout::new(&node)
            .children()
            .next()
            .unwrap()
            .children()
            .next()
            .unwrap()
            .children()
            .map(|layout| layout.bounds())
            .collect()
    }

    fn build(&mut self) -> (UserInterface<'_>, &mut cosmic::Renderer) {
        let bar = widget::row::with_children(self.window.app.header_start());
        let ui = UserInterface::build(
            widget::container(bar).max_width(self.width),
            Size::new(900.0, 900.0),
            self.cache.take().unwrap(),
            &mut self.renderer,
        );
        (ui, &mut self.renderer)
    }

    /// Draws the bar once, with the pointer at `at`, and returns the tools that `event` ran.
    fn draw(&mut self, at: Point, event: MouseEvent) -> Vec<usize> {
        let mut messages = Vec::new();
        let (mut ui, renderer) = self.build();
        let _ = ui.update(
            &[Event::Mouse(event)],
            cosmic::iced::mouse::Cursor::Available(at),
            renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        self.cache = Some(ui.into_cache());

        let mut ran = Vec::new();
        for message in messages {
            match message {
                Message::TabMessage(_, tab::Message::RunContextAction(tool)) => ran.push(tool),
                Message::MenuBarSurface(_) => {
                    let task = self.window.app.update(message);
                    self.apply_surface_actions(task);
                }
                _ => {}
            }
        }
        ran
    }

    /// Lets libcosmic take note of the width of the bar.
    fn apply_surface_actions(&mut self, task: Task<Message>) {
        use cosmic::iced::runtime::{Action, task::into_stream};
        use iced_test::futures::futures::{StreamExt, executor::block_on};

        let Some(actions) = into_stream(task) else {
            return;
        };
        for action in block_on(actions.collect::<Vec<_>>()) {
            if let Action::Output(cosmic::Action::Surface(action)) = action {
                let _ = self.window.surface_update(action);
            }
        }
    }

    /// Whether the next draw shows the single menu button.
    fn is_folded(&mut self) -> bool {
        let folded = widget::Id::new(format!(
            "menu_bar_collapsed_{}",
            self.window.app.menu_bar_id
        ));
        let (ui, _) = self.build();
        let found = ui.find(&folded).is_some();
        self.cache = Some(ui.into_cache());
        found
    }

    fn move_to(&mut self, at: Point) {
        let ran = self.draw(at, MouseEvent::CursorMoved { position: at });
        assert!(ran.is_empty());
    }

    /// Clicks at `at` and returns the tools that this ran.
    fn click(&mut self, at: Point) -> Vec<usize> {
        use cosmic::iced::mouse::Button::Left;

        self.move_to(at);
        let mut ran = self.draw(at, MouseEvent::ButtonPressed(Left));
        ran.extend(self.draw(at, MouseEvent::ButtonReleased(Left)));
        self.move_to(at);
        ran
    }
}

/// Lists of tools before and after a change of the file.
fn tool_changes() -> [[Vec<ContextActionPreset>; 2]; 5] {
    [
        [&[][..], &["A"]],
        [&["A"], &[]],
        [&["A", "B", "C"], &["C"]],
        [&["A"], &["B", "A", "C"]],
        [&["A", "B"], &["B", "A"]],
    ]
    .map(|change| change.map(|names| names.iter().map(|name| tool(name, &["true"])).collect()))
}

/// The position of the last tool, as a click on it returns it.
fn last(tools: &[ContextActionPreset]) -> Vec<usize> {
    tools.len().checked_sub(1).into_iter().collect()
}

/// libcosmic panics if entries go away below an open menu.
#[test]
fn tools_can_change_while_a_menu_is_open() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let mut bar = Bar::new(app_in(tmp.path()), 900.0);
    for [before, after] in tool_changes() {
        for opened in 0..6 {
            bar.set_tools(&before);
            let roots = bar.roots();
            assert_eq!(roots.len(), 6);
            assert!(bar.click(roots[opened].center()).is_empty());
            bar.set_tools(&after);

            // The outdated menu is gone and the bar offers the changed tools.
            let tools = bar.roots()[4];
            let row = Point::new(
                tools.center().x + 30.0,
                tools.y + tools.height + 18.0 + 36.0 * (after.len().max(1) - 1) as f32,
            );
            assert!(bar.click(row).is_empty(), "{before:?} {after:?} {opened}");
            assert!(bar.click(tools.center()).is_empty());
            assert_eq!(
                bar.click(row),
                last(&after),
                "{before:?} {after:?} {opened}"
            );
        }
    }
}

/// libcosmic folds the bar only if it finds the width that it measured on an earlier draw.
#[test]
fn a_narrow_menu_bar_stays_folded_when_tools_change() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let (narrow, wide) = (150.0, 900.0);
    let button = Point::new(20.0, 14.0);
    let away = Point::new(800.0, 890.0);
    // File, Edit, View, Sort and Tools stand below each other
    let row = |x, row: usize| Point::new(x, 42.0 + 36.0 * row as f32);
    let tools_row = 4;

    let mut bar = Bar::new(app_in(tmp.path()), narrow);
    for [before, after] in tool_changes() {
        for opened in 0..=tools_row {
            bar.set_tools(&before);
            bar.width = narrow;
            bar.move_to(away);
            assert!(bar.is_folded(), "{before:?}");
            assert!(bar.click(button).is_empty());
            bar.move_to(row(60.0, opened));
            bar.move_to(row(60.0, opened));

            bar.set_tools(&after);
            bar.move_to(away);
            assert!(bar.is_folded(), "{before:?} {after:?} {opened}");
            assert!(bar.click(button).is_empty());
            bar.move_to(row(60.0, tools_row));
            bar.move_to(row(60.0, tools_row));
            let last_row = row(200.0, tools_row + after.len().max(1) - 1);
            let ran = bar.click(last_row);
            assert_eq!(ran, last(&after), "{before:?} {after:?} {opened}");

            bar.width = wide;
            bar.move_to(away);
            bar.move_to(away);
            assert!(!bar.is_folded(), "{before:?} {after:?} {opened}");
        }
    }
}
