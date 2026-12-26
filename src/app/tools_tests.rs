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
/// is off, or else the number of tasks it gave the window: closing a shown message is one,
/// and the toaster draws that message where the widget search of the tests cannot see it.
fn click_tool(app: &mut App, row: u8, render: &str) -> Option<usize> {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(900.0, 400.0),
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
    messages
        .into_iter()
        .map(|message| app.update(message).units())
        .reduce(|a, b| a + b)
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

    // The first message to a tab also scrolls it to its top, which is a task
    assert!(click_tool(&mut app, 0, "tools-failing").is_some());
    wait_for(&ran);
    assert_eq!(click_tool(&mut app, 0, "tools-failing"), Some(0));

    for row in 1..4 {
        assert_eq!(
            click_tool(&mut app, row, "tools-failing"),
            Some(1),
            "row {row}"
        );
    }
    let paths = [dir.join("a.txt")];
    let tools = &app.config.context_actions;
    assert_eq!(tools[0].run(&paths, Some(dir)), Ok(()));
    let message = tools[1].run(&paths, Some(dir)).unwrap_err();
    assert!(message.contains("Missing"), "{message}");
    assert!(message.contains("/nonexistent/tool"), "{message}");
    assert!(message.contains("No such file"), "{message}");
    assert!(tools[2].run(&paths, None).unwrap_err().contains("Quote"));
    assert!(tools[3].run(&paths, None).unwrap_err().contains("Empty"));

    if std::env::var_os("KTASK_ARTIFACT_DIR").is_some() {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 400.0),
            app.view(),
        );
        save(&mut ui, "tools-cannot-start");
    }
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

    fn build(&mut self) -> (UserInterface<'_>, &mut cosmic::Renderer) {
        let bar = widget::row::with_children(self.window.app.header_start());
        let ui = UserInterface::build(
            widget::container(bar).max_width(self.width),
            Size::new(900.0, 400.0),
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
    let last_row = |tools: usize| Point::new(TOOLS.x + 30.0, 19.0 + 36.0 * tools as f32);

    let mut bar = Bar::new(app_in(tmp.path()), 900.0);
    for [before, after] in tool_changes() {
        // File, Edit, View, Sort and Tools
        for x in [25.0, 75.0, 130.0, 187.0, TOOLS.x] {
            bar.set_tools(&before);
            assert!(bar.click(Point::new(x, TOOLS.y)).is_empty());
            bar.set_tools(&after);

            // The outdated menu is gone and the bar offers the changed tools
            let row = last_row(after.len().max(1));
            assert!(bar.click(row).is_empty(), "{before:?} {after:?} {x}");
            assert!(bar.click(TOOLS).is_empty());
            assert_eq!(bar.click(row), last(&after), "{before:?} {after:?} {x}");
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
    let away = Point::new(800.0, 390.0);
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
