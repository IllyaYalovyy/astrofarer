use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use cosmic::iced::clipboard::dnd::{DndEvent, DndSurface, OfferEvent};
use cosmic::iced::keyboard::key::{Code, Named};
use cosmic::iced::mouse::Event as MouseEvent;
use cosmic::iced::{Event, Point, Rectangle, Size};
use cosmic::widget::segmented_button::InsertPosition;

const WINDOW: Size = Size::new(1000.0, 600.0);

/// A folder with `a/apple.txt`, `a/avocado.txt` and `b/banana.txt`.
fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    for (dir, file) in [(&a, "apple.txt"), (&a, "avocado.txt"), (&b, "banana.txt")] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(file), file).unwrap();
    }
    (tmp, a, b)
}

/// Lists the folder a tab shows, as its rescan would.
fn scan(app: &mut App, entity: Entity) {
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    let (parent, mut items) = tab.location.scan(IconSizes::default());
    tab.parent_item_opt = parent;
    items.sort_by(|a, b| a.name.cmp(&b.name));
    tab.set_items(items);
}

fn select(app: &mut App, entity: Entity, name: &str) {
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.name == name;
    }
}

/// Location, history, selection and scroll position of a tab.
fn state(app: &App, entity: Entity) -> (Location, Vec<Location>, Vec<String>, Option<f32>) {
    let tab = app.tab_model.data::<Tab>(entity).unwrap();
    let selected = tab
        .items_opt
        .iter()
        .flatten()
        .filter(|item| item.state.selected)
        .map(|item| item.name.clone())
        .collect();
    (
        tab.location.clone(),
        tab.history.clone(),
        selected,
        tab.scroll_opt.map(|scroll| scroll.y),
    )
}

fn scrollable_id(app: &App, entity: Entity) -> widget::Id {
    app.tab_model
        .data::<Tab>(entity)
        .unwrap()
        .scrollable_id
        .clone()
}

fn navigate(app: &mut App, entity: Entity, dir: &Path) {
    let location = Location::Path(dir.to_path_buf());
    let _ = app.update_and_answer(Message::TabMessage(
        Some(entity),
        tab::Message::Location(location),
    ));
    scan(app, entity);
}

/// An app showing `a`, split, with `apple.txt` selected and scrolled on the left
/// and the right pane moved to `b` with `banana.txt` selected and scrolled.
fn split_app(a: &Path, b: &Path) -> (App, Entity, Entity) {
    let mut app = app_in(a);
    let left = app.tab_model.active();
    scan(&mut app, left);
    select(&mut app, left, "apple.txt");
    app.tab_model.data_mut::<Tab>(left).unwrap().scroll_opt =
        Some(AbsoluteOffset { x: 0.0, y: 120.0 });

    let _ = app.update_and_answer(Message::SplitToggle);
    let split = app.split_panes().expect("split view is on");
    assert_eq!(split.panes[0], left);
    let right = split.panes[1];
    assert!(
        app.tab_model.is_active(left),
        "the first pane keeps the focus"
    );
    assert_eq!(app.tab_model.position(right), Some(1));
    assert_eq!(state(&app, right).0, state(&app, left).0);

    let _ = app.update(Message::SplitFocus(right));
    assert!(app.tab_model.is_active(right));
    navigate(&mut app, right, b);
    select(&mut app, right, "banana.txt");
    app.tab_model.data_mut::<Tab>(right).unwrap().scroll_opt =
        Some(AbsoluteOffset { x: 0.0, y: 40.0 });
    (app, left, right)
}

#[test]
fn navigating_one_pane_leaves_the_other_unchanged() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    let a_loc = Location::Path(a.clone()).normalize();
    let b_loc = Location::Path(b.clone()).normalize();

    let left_before = (
        a_loc.clone(),
        vec![a_loc.clone()],
        vec!["apple.txt".to_string()],
        Some(120.0),
    );
    assert_eq!(state(&app, left), left_before);
    let right_after_b = (
        b_loc.clone(),
        vec![a_loc.clone(), b_loc.clone()],
        vec!["banana.txt".to_string()],
        Some(40.0),
    );
    assert_eq!(state(&app, right), right_after_b);
    // Each pane scrolls its own scrollable
    assert_eq!(scrollable_id(&app, left), app.scrollable_id);
    assert_eq!(scrollable_id(&app, right), app.split_scrollable_id);

    // Actions follow the focus: going back moves only the right pane
    let _ = app.update_and_answer(Action::HistoryPrevious.message(None));
    assert_eq!(state(&app, right).0, a_loc);
    assert_eq!(state(&app, left), left_before);
    let _ = app.update_and_answer(Action::HistoryNext.message(None));
    scan(&mut app, right);
    select(&mut app, right, "banana.txt");
    app.tab_model.data_mut::<Tab>(right).unwrap().scroll_opt =
        Some(AbsoluteOffset { x: 0.0, y: 40.0 });

    // Navigating the left pane leaves the right one alone
    let _ = app.update(Message::SplitFocus(left));
    assert!(app.tab_model.is_active(left));
    navigate(&mut app, left, &b);
    select(&mut app, left, "");
    assert_eq!(state(&app, left).0, b_loc);
    assert_eq!(state(&app, right).0, b_loc);
    assert_eq!(state(&app, right).2, ["banana.txt"]);
    assert_eq!(state(&app, right).3, Some(40.0));

    // Another tab is shown alone, and the split tab comes back as it was left
    let _ = app.open_tab(Location::Path(a.clone()), true, None);
    let _ = app.answer();
    let third = app.tab_model.active();
    assert!(![left, right].contains(&third));
    assert_eq!(app.split_panes(), None);
    assert_eq!(scrollable_id(&app, third), app.scrollable_id);
    let _ = app.update(Message::TabActivate(left));
    let split = app.split_panes().unwrap();
    assert_eq!((split.panes, split.focused), ([left, right], 0));
    assert_eq!(scrollable_id(&app, right), app.split_scrollable_id);
    assert_eq!(state(&app, right).2, ["banana.txt"]);
    assert_eq!(state(&app, right).3, Some(40.0));
}

/// The titles of the tab bar, with the shown tab in brackets.
fn tab_bar(app: &App) -> Vec<String> {
    let bar = app.tab_model.bar();
    bar.iter()
        .map(|item| {
            let title = bar.text(item).unwrap();
            if bar.is_active(item) {
                format!("[{title}]")
            } else {
                title.to_string()
            }
        })
        .collect()
}

#[test]
fn a_split_view_is_one_tab_which_keeps_its_panes() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    assert_eq!(tab_bar(&app), ["[a | b]"]);
    let other = tmp.path().join("other");
    fs::create_dir(&other).unwrap();
    let _ = app.open_tab(Location::Path(other.clone()), true, None);
    let _ = app.answer();
    let third = app.tab_model.active();
    assert_eq!(tab_bar(&app), ["a | b", "[other]"]);
    save_window(&app, "split-other-tab-shown");

    // The other tab can be split too, without a change to the first
    let _ = app.update_and_answer(Message::SplitToggle);
    assert_eq!(tab_bar(&app), ["a | b", "[other | other]"]);
    let _ = app.update(Action::TabNext.message(None));
    assert!(
        app.tab_model.is_active(right),
        "the pane that had the focus"
    );
    assert_eq!(app.split_panes().unwrap().panes, [left, right]);
    save_window(&app, "split-tab-shown");
    let _ = app.update(Action::TabPrev.message(None));
    assert!(app.tab_model.is_active(third));

    // Closing that split leaves the first one alone
    let _ = app.update_and_answer(Message::SplitToggle);
    assert_eq!(tab_bar(&app), ["a | b", "[other]"]);
    let _ = app.update(Message::TabActivate(left));
    assert_eq!(app.split_panes().unwrap().panes, [left, right]);

    // The close button of a tab closes both its panes
    let _ = app.update(Message::TabCloseAllPanes(left));
    assert_eq!(tab_bar(&app), ["[other]"]);
    assert_eq!(app.tab_model.len(), 1);
    assert!(app.tab_model.is_active(third));
}

#[test]
fn moving_a_split_tab_keeps_its_panes_together() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    for name in ["c", "d"] {
        let dir = tmp.path().join(name);
        fs::create_dir(&dir).unwrap();
        let _ = app.open_tab(Location::Path(dir), false, None);
        let _ = app.answer();
    }
    assert_eq!(tab_bar(&app), ["[a | b]", "c", "d"]);
    let items: Vec<Entity> = app.tab_model.bar().iter().collect();
    let drag = |app: &mut App, dragged: usize, target: usize, position: InsertPosition| {
        let _ = app.update(Message::ReorderTab(ReorderEvent {
            dragged: items[dragged],
            target: items[target],
            position,
        }));
    };
    drag(&mut app, 0, 1, InsertPosition::After);
    assert_eq!(tab_bar(&app), ["c", "[a | b]", "d"]);
    drag(&mut app, 2, 0, InsertPosition::Before);
    assert_eq!(tab_bar(&app), ["c", "[d]", "a | b"]);
    drag(&mut app, 1, 0, InsertPosition::Before);
    assert_eq!(tab_bar(&app), ["d", "[c]", "a | b"]);
    assert_eq!(app.tab_model.bar().iter().last(), Some(items[0]));

    // Swapped and closed, the split leaves its other pane in the same place
    let _ = app.update(Message::TabActivate(left));
    press_swap(&mut app);
    assert_eq!(tab_bar(&app), ["d", "c", "[b | a]"]);
    let _ = app.update(Message::TabClose(None));
    assert_eq!(tab_bar(&app), ["d", "c", "[b]"]);
    assert!(app.tab_model.is_active(right));
}

#[test]
fn closing_the_split_keeps_the_focused_pane_and_its_location() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    for keep_right in [true, false] {
        let (mut app, left, right) = split_app(&a, &b);
        let (kept, closed) = if keep_right {
            (right, left)
        } else {
            let _ = app.update(Message::SplitFocus(left));
            (left, right)
        };
        let kept_state = state(&app, kept);

        let _ = app.update_and_answer(Action::SplitView.message(None));
        assert_eq!(app.split_panes(), None);
        assert_eq!(app.tab_model.len(), 1);
        assert!(!app.tab_model.contains_item(closed));
        assert!(app.tab_model.is_active(kept));
        assert_eq!(state(&app, kept), kept_state);
        // Shown alone, it uses the window's scrollable again
        assert_eq!(scrollable_id(&app, kept), app.scrollable_id);
        if keep_right {
            save_window(&app, "split-closed-kept-right");
        }
    }
}

#[test]
fn closing_a_panes_tab_leaves_the_other_pane() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    let left_state = state(&app, left);
    // Ctrl+W in the focused right pane
    let _ = app.update(Action::TabClose.message(None));
    assert_eq!(app.split_panes(), None);
    assert!(app.tab_model.is_active(left));
    assert!(!app.tab_model.contains_item(right));
    assert_eq!(state(&app, left), left_state);
}

/// Saves the window to `KTASK_ARTIFACT_DIR` as `name` when it is set; use
/// `ICED_TEST_BACKEND=tiny-skia`.
fn save_window(app: &App, name: &str) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view())
            .snapshot(&cosmic::Theme::dark())
            .expect("render the window")
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .expect("write the window render");
    }
}

/// Clicks `text` in the window and returns what that sends.
fn click_text(app: &App, text: &str) -> Vec<Message> {
    let mut ui =
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view());
    let at = ui
        .find(text.to_owned())
        .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
        .bounds()
        .center();
    ui.point_at(at);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
    let _ = ui.simulate(iced_test::simulator::click());
    ui.into_messages().collect()
}

#[test]
fn a_click_in_the_other_pane_focuses_it_before_selecting() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    let _ = app.update(Message::SplitFocus(left));
    let left_state = state(&app, left);
    save_window(&app, "split-left-focused");

    // banana.txt is only shown in the right pane; the view lets names wrap after dots
    let banana = "banana.\u{200b}txt";
    let messages = click_text(&app, banana);
    let focus = messages
        .iter()
        .position(|message| matches!(message, Message::SplitFocus(entity) if *entity == right));
    let click = messages.iter().position(|message| {
        matches!(
            message,
            Message::TabMessage(_, tab::Message::Click(Some(_)))
        )
    });
    assert!(
        focus.is_some() && focus < click,
        "the pane is focused before the click is handled: {messages:?}"
    );
    assert!(
        messages.iter().all(|message| match message {
            Message::TabMessage(Some(entity), tab::Message::Click(_)) => *entity == right,
            Message::SplitFocus(entity) => *entity == right,
            _ => true,
        }),
        "{messages:?}"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert!(app.tab_model.is_active(right));
    assert_eq!(state(&app, left), left_state);
    save_window(&app, "split-right-clicked");

    assert_eq!(state(&app, right).2, ["banana.txt"]);

    // In the focused pane a click only selects
    let messages = click_text(&app, banana);
    assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::TabMessage(Some(entity), tab::Message::Click(Some(_))) if *entity == right)),
            "{messages:?}"
        );
    assert!(
        !messages
            .iter()
            .any(|message| matches!(message, Message::SplitFocus(_))),
        "{messages:?}"
    );
}

/// Presses a key in the main window, the way the window's key events arrive.
fn press(app: &mut App, modifiers: Modifiers, key: Key, code: Code) {
    let window_id = app.core.main_window_id().unwrap_or_else(|| {
        let id = window::Id::unique();
        app.core.set_main_window_id(Some(id));
        id
    });
    let _ = app.update_and_answer(Message::Key(
        window_id,
        modifiers,
        key,
        Physical::Code(code),
        None,
    ));
}

fn press_f6(app: &mut App) {
    press(app, Modifiers::empty(), Key::Named(Named::F6), Code::F6);
}

fn press_swap(app: &mut App) {
    press(app, Modifiers::CTRL, Key::Character("u".into()), Code::KeyU);
}

fn press_open_opposite(app: &mut App) {
    press(
        app,
        Modifiers::CTRL | Modifiers::SHIFT,
        Key::Named(Named::Enter),
        Code::Enter,
    );
}

/// The pane drawn as focused: the active tab, with the accent outline, and
/// the other pane's tab with a muted selection.
fn outlined(app: &App) -> Entity {
    let split = app.split_panes().expect("split view is on");
    let focused = split.panes[split.focused];
    assert!(app.tab_model.is_active(focused));
    let flags = split
        .panes
        .map(|pane| app.tab_model.data::<Tab>(pane).unwrap().unfocused_pane);
    let mut expected = [true, true];
    expected[split.focused] = false;
    assert_eq!(flags, expected, "only the other pane is muted");
    focused
}

/// Opens the rename dialog with F2 and returns the paths it asks to rename.
fn rename_with_f2(app: &mut App) -> Vec<PathBuf> {
    press(app, Modifiers::empty(), Key::Named(Named::F2), Code::F2);
    let mut renamed = Vec::new();
    while let Some((page, _)) = app.dialog_pages.pop_front() {
        if let DialogPage::RenameItem { from, .. } = page {
            renamed.push(from);
        }
    }
    renamed
}

/// Puts both panes at the top, so a render shows every item; the simulator
/// does not scroll to the offsets `split_app` sets.
fn unscroll(app: &mut App, panes: [Entity; 2]) {
    for pane in panes {
        app.tab_model.data_mut::<Tab>(pane).unwrap().scroll_opt = None;
    }
}

#[test]
fn keyboard_actions_follow_the_outlined_pane() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    assert_eq!(outlined(&app), right);
    assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);

    // F6 moves the outline and the keys to the left pane
    press_f6(&mut app);
    assert_eq!(outlined(&app), left);
    save_window(&app, "split-f6-left-focused");
    assert_eq!(rename_with_f2(&mut app), [a.join("apple.txt")]);
    press(
        &mut app,
        Modifiers::CTRL,
        Key::Character("a".into()),
        Code::KeyA,
    );
    assert_eq!(state(&app, left).2, ["apple.txt", "avocado.txt"]);
    assert_eq!(state(&app, right).2, ["banana.txt"]);

    // and back again
    press_f6(&mut app);
    assert_eq!(outlined(&app), right);
    save_window(&app, "split-f6-right-focused");
    assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);
    assert_eq!(state(&app, left).2, ["apple.txt", "avocado.txt"]);

    // Closing the split leaves one pane, which is not muted
    let _ = app.update_and_answer(Message::SplitToggle);
    let tab = app.tab_model.data::<Tab>(right).unwrap();
    assert!(!tab.unfocused_pane);
    press_f6(&mut app);
    press_swap(&mut app);
    assert!(app.split_panes().is_none() && app.tab_model.is_active(right));
}

#[test]
fn swapping_sides_keeps_the_focus_on_its_tab() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    let (left_state, right_state) = (state(&app, left), state(&app, right));

    press_swap(&mut app);
    let split = app.split_panes().unwrap();
    assert_eq!((split.panes, split.focused), ([right, left], 0));
    assert_eq!(outlined(&app), right);
    // Each side keeps its scrollable; the tab bar lists the panes in their new order
    assert_eq!(scrollable_id(&app, right), app.scrollable_id);
    assert_eq!(scrollable_id(&app, left), app.split_scrollable_id);
    assert!(app.tab_model.position(right) < app.tab_model.position(left));
    assert_eq!(state(&app, left), left_state);
    assert_eq!(state(&app, right), right_state);
    save_window(&app, "split-swapped");
    assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);

    // A click in the pane now on the right still focuses that pane
    let _ = app.update(Message::SplitFocus(left));
    assert_eq!(outlined(&app), left);
    assert_eq!(rename_with_f2(&mut app), [a.join("apple.txt")]);

    press_swap(&mut app);
    let split = app.split_panes().unwrap();
    assert_eq!((split.panes, split.focused), ([left, right], 0));
    assert_eq!(outlined(&app), left);
    assert_eq!(scrollable_id(&app, left), app.scrollable_id);
    assert_eq!(scrollable_id(&app, right), app.split_scrollable_id);
    assert!(app.tab_model.position(left) < app.tab_model.position(right));
}

#[test]
fn a_folder_opens_opposite_and_the_focus_stays() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let root = tmp.path().to_path_buf();
    let loc = |path: &Path| Location::Path(path.to_path_buf()).normalize();
    let mut app = app_in(&root);
    let left = app.tab_model.active();
    scan(&mut app, left);
    select(&mut app, left, "a");

    // Without a split view, the folder opens in a new pane beside this one
    press_open_opposite(&mut app);
    let split = app.split_panes().expect("split view is on");
    let right = split.panes[1];
    assert_eq!(split.panes[0], left);
    assert_eq!(outlined(&app), left);
    assert_eq!(state(&app, right).0, loc(&a));
    assert_eq!(state(&app, left).0, loc(&root));
    assert_eq!(state(&app, left).2, ["a"]);
    scan(&mut app, right);
    save_window(&app, "split-opened-opposite");

    // With one, the other pane goes there and keeps its history
    select(&mut app, left, "b");
    press_open_opposite(&mut app);
    assert_eq!(state(&app, right).0, loc(&b));
    assert_eq!(state(&app, right).1, [loc(&a), loc(&b)]);
    assert_eq!(outlined(&app), left);
    assert_eq!(state(&app, left).0, loc(&root));
    assert_eq!(state(&app, left).2, ["b"]);
    scan(&mut app, right);

    // From the right pane, a selected file opens its own folder on the left
    press_f6(&mut app);
    assert_eq!(outlined(&app), right);
    select(&mut app, right, "banana.txt");
    press_open_opposite(&mut app);
    assert_eq!(state(&app, left).0, loc(&b));
    assert_eq!(outlined(&app), right);
    assert_eq!(state(&app, right).0, loc(&b));

    // Nothing selected: the focused pane's folder
    navigate(&mut app, right, &a);
    select(&mut app, right, "");
    press_open_opposite(&mut app);
    assert_eq!(state(&app, left).0, loc(&a));
    assert_eq!(outlined(&app), right);
}

struct NoSurface;

impl cosmic::iced::runtime::window::raw_window_handle::HasWindowHandle for NoSurface {
    fn window_handle(
        &self,
    ) -> Result<
        cosmic::iced::runtime::window::raw_window_handle::WindowHandle<'_>,
        cosmic::iced::runtime::window::raw_window_handle::HandleError,
    > {
        Err(cosmic::iced::runtime::window::raw_window_handle::HandleError::Unavailable)
    }
}

/// Changes the keys held in the main window, the way the window reports them.
fn hold(app: &mut App, modifiers: Modifiers) {
    let window_id = app.core.main_window_id().unwrap_or_else(|| {
        let id = window::Id::unique();
        app.core.set_main_window_id(Some(id));
        id
    });
    let _ = app.update(Message::ModifiersChanged(window_id, modifiers));
    assert_eq!(app.modifiers, modifiers);
}

fn center_of(app: &App, text: &str) -> Point {
    iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view())
        .find(text.to_owned())
        .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
        .bounds()
        .center()
}

const URI_LIST: &str = "text/uri-list";

type WindowUi<'a> = iced_test::runtime::UserInterface<'a, Message, cosmic::Theme, cosmic::Renderer>;

/// The window as the runtime builds it, with a renderer for it.
fn window_ui(app: &App) -> (WindowUi<'_>, cosmic::Renderer) {
    use cosmic::iced::core::renderer::Headless;
    use iced_test::runtime::{UserInterface, user_interface};

    let mut renderer =
        iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .expect("headless renderer");
    let ui = UserInterface::build(
        app.view(),
        WINDOW,
        user_interface::Cache::default(),
        &mut renderer,
    );
    (ui, renderer)
}

/// The places where the window takes drops, innermost first, as the compositor gets them.
fn destinations(
    ui: &WindowUi<'_>,
    renderer: &cosmic::Renderer,
) -> Vec<cosmic::iced::clipboard::dnd::DndDestinationRectangle> {
    ui.dnd_rectangles(0, renderer).into_rectangles()
}

/// The destination the compositor picks at `at` for data of `mime`.
fn destination_at(
    destinations: &[cosmic::iced::clipboard::dnd::DndDestinationRectangle],
    at: Point,
    mime: &str,
) -> Option<cosmic::iced::clipboard::dnd::DndDestinationRectangle> {
    let (x, y) = (f64::from(at.x), f64::from(at.y));
    destinations
        .iter()
        .find(|d| {
            let r = &d.rectangle;
            (r.x..r.x + r.width).contains(&x)
                && (r.y..r.y + r.height).contains(&y)
                && d.mime_types.iter().any(|m| m == mime)
        })
        .cloned()
}

/// Drags `paths` from a source offering copy and move into the window and drops them
/// at `at`, as the compositor does: the innermost destination registered there gets
/// them with the action chosen from what it accepts and prefers (smithay's default
/// chooser). Returns what the window reports, the accepted and preferred actions of
/// that destination and the chosen action.
fn drop_at(
    app: &App,
    paths: &[&Path],
    at: Point,
) -> (Vec<Message>, (DndAction, DndAction), DndAction) {
    let mime = URI_LIST.to_string();
    let (mut ui, mut renderer) = window_ui(app);
    let (x, y) = (f64::from(at.x), f64::from(at.y));
    let destination = destination_at(&destinations(&ui, &renderer), at, &mime)
        .unwrap_or_else(|| panic!("no drop is delivered at {at:?}"));
    let available = (DndAction::Copy | DndAction::Move).intersection(destination.actions);
    let action = [destination.preferred, DndAction::Copy, DndAction::Move]
        .into_iter()
        .find(|a| !a.is_empty() && available.contains(*a))
        .unwrap_or(DndAction::empty());

    let data: String = paths
        .iter()
        .map(|path| format!("{}\r\n", url::Url::from_file_path(path).unwrap()))
        .collect();
    let id = Some(destination.id);
    let events: Vec<_> = [
        OfferEvent::Enter {
            x,
            y,
            mime_types: vec![mime.clone()],
            surface: DndSurface(Arc::new(NoSurface)),
        },
        OfferEvent::SelectedAction(action),
        OfferEvent::Motion { x, y },
        OfferEvent::Drop,
        OfferEvent::Data {
            data: data.into_bytes(),
            mime_type: mime,
        },
    ]
    .into_iter()
    .map(|offer| Event::Dnd(DndEvent::Offer(id, offer)))
    .collect();
    let mut messages = Vec::new();
    let _ = ui.update(
        &events,
        cosmic::iced::mouse::Cursor::Available(at),
        &mut renderer,
        &mut cosmic::iced::core::clipboard::Null,
        &mut messages,
    );
    (
        messages,
        (destination.actions, destination.preferred),
        action,
    )
}

/// Delivers what a drop reported: the target is entered, highlighted, then dropped on.
/// Returns the operation it started, if any, and the number of tasks the drop gave the
/// window. A refused drop only shows a message, whose closing is its one task: the
/// toaster draws it in an overlay, which the widget search of the tests cannot see.
fn deliver_drop(
    app: &mut App,
    messages: Vec<Message>,
    pane: Entity,
    to: &Path,
    render: Option<&str>,
) -> (Option<Operation>, usize) {
    let to = Location::Path(to.to_path_buf()).normalize();
    // Besides the pane noticing its size and the pointer
    let messages: Vec<_> = messages
        .into_iter()
        .filter(|m| {
            matches!(
                m,
                Message::TabMessage(_, tab::Message::DndEnter(_) | tab::Message::Drop(_))
            )
        })
        .collect();
    let [enter, drop] = <[Message; 2]>::try_from(messages).expect("an enter and a drop");
    assert!(
        matches!(&enter, Message::TabMessage(Some(e), tab::Message::DndEnter(l))
                if *e == pane && l.normalize() == to),
        "{enter:?}"
    );
    assert!(
        matches!(&drop, Message::TabMessage(Some(e), tab::Message::Drop(Some((l, _))))
                if *e == pane && l.normalize() == to),
        "{drop:?}"
    );
    let _ = app.update(enter);
    let hovered = |app: &App| {
        app.tab_model
            .data::<Tab>(pane)
            .unwrap()
            .dnd_hovered
            .as_ref()
            .map(|(l, _)| l.normalize())
    };
    // The target is highlighted while the files are over it
    assert_eq!(hovered(app), Some(to));
    if let Some(name) = render {
        save_window(app, name);
    }
    let before = app.pending_operations.len();
    let tasks = app.update(drop).units();
    assert_eq!(hovered(app), None);
    assert!(app.pending_operations.len() <= before + 1);
    let operation = (app.pending_operations.len() > before)
        .then(|| app.pending_operations.pop_last().unwrap().1.0);
    (operation, tasks)
}

#[test]
fn drops_on_the_other_pane_copy_or_move_as_the_keys_say() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
    let inbox = b.join("inbox");
    fs::create_dir(&inbox).unwrap();
    let (mut app, left, right) = split_app(&a, &b);
    // Dragged from the focused left pane into the right one
    let _ = app.update(Message::SplitFocus(left));
    let apple = a.join("apple.txt");
    let on_inbox = center_of(&app, "inbox");
    let banana = center_of(&app, "banana.\u{200b}txt");
    let on_background = Point::new(banana.x, banana.y + 200.0);
    let both = DndAction::Copy | DndAction::Move;

    for (to, at) in [(&inbox, on_inbox), (&b, on_background)] {
        for (keys, accepted, expected) in [
            (Modifiers::empty(), (both, DndAction::Move), DndAction::Move),
            (
                Modifiers::CTRL,
                (DndAction::Copy, DndAction::Copy),
                DndAction::Copy,
            ),
            (
                Modifiers::SHIFT,
                (DndAction::Move, DndAction::Move),
                DndAction::Move,
            ),
            // Both keys ask for a link, which is not offered: the default stands
            (
                Modifiers::CTRL | Modifiers::SHIFT,
                (both, DndAction::Move),
                DndAction::Move,
            ),
        ] {
            let case = format!("{keys:?} over {to:?}");
            hold(&mut app, keys);
            let (messages, offered, chosen) = drop_at(&app, &[&apple], at);
            assert_eq!((offered, chosen), (accepted, expected), "{case}");
            let render =
                (to == &inbox && keys == Modifiers::CTRL).then_some("split-drop-hover-inbox");
            let (operation, _) = deliver_drop(&mut app, messages, right, to, render);
            match operation {
                Some(Operation::Copy {
                    paths, to: into, ..
                }) if expected == DndAction::Copy => {
                    assert_eq!((paths, &into), (vec![apple.clone()], to), "{case}");
                }
                Some(Operation::Move {
                    paths,
                    to: into,
                    cross_device_copy,
                    ..
                }) if expected == DndAction::Move => {
                    assert_eq!((paths, &into), (vec![apple.clone()], to), "{case}");
                    // Only a move without a key copies to another file system
                    assert_eq!(cross_device_copy, keys != Modifiers::SHIFT, "{case}");
                }
                other => panic!("{case}: unexpected {other:?}"),
            }
        }
    }

    // A key pressed or released over the folder, after the action was chosen, still
    // decides: the compositor only chooses again on entering another destination.
    for (entered, dropped, expected) in [
        (Modifiers::empty(), Modifiers::CTRL, "copy"),
        (Modifiers::empty(), Modifiers::SHIFT, "move"),
        (Modifiers::CTRL, Modifiers::SHIFT, "move"),
        (Modifiers::CTRL, Modifiers::empty(), "copy"),
        (Modifiers::SHIFT, Modifiers::empty(), "move or copy across"),
    ] {
        hold(&mut app, entered);
        let (messages, _, _) = drop_at(&app, &[&apple], on_inbox);
        hold(&mut app, dropped);
        let (operation, _) = deliver_drop(&mut app, messages, right, &inbox, None);
        let done = match operation {
            Some(Operation::Copy { .. }) => "copy",
            Some(Operation::Move {
                cross_device_copy: false,
                ..
            }) => "move",
            Some(Operation::Move {
                cross_device_copy: true,
                ..
            }) => "move or copy across",
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(done, expected, "{entered:?} then {dropped:?}");
    }
    // Nothing was copied or moved: the operations were only queued here
    assert!(apple.exists() && fs::read_dir(&inbox).unwrap().next().is_none());
}

#[test]
fn a_folder_dropped_into_itself_is_rejected() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
    let inner = a.join("inner");
    fs::create_dir_all(inner.join("deep")).unwrap();
    // A link to the folder inside, which leads into `a` too
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&inner, &link).unwrap();
    let (mut app, left, right) = split_app(&a, &b);
    // The right pane shows the contents of `a`, which is dragged from the left
    navigate(&mut app, right, &a);
    let _ = app.update(Message::SplitFocus(left));
    navigate(&mut app, left, &b);
    let on_inner = center_of(&app, "inner");
    let apple = center_of(&app, "apple.\u{200b}txt");
    let on_background = Point::new(apple.x, apple.y + 200.0);

    for keys in [Modifiers::empty(), Modifiers::CTRL, Modifiers::SHIFT] {
        hold(&mut app, keys);
        // Into a folder inside it: refused, and the window says why
        let (messages, _, _) = drop_at(&app, &[&a], on_inner);
        let render = (keys == Modifiers::CTRL).then_some("split-drop-into-itself");
        let refused = (None, 1);
        assert_eq!(
            deliver_drop(&mut app, messages, right, &inner, None),
            refused,
            "{keys:?}"
        );
        if let Some(name) = render {
            save_window(&app, name);
        }
        // With a file beside it, nothing at all is copied or moved
        let (messages, _, _) = drop_at(&app, &[&b.join("banana.txt"), &a], on_inner);
        assert_eq!(
            deliver_drop(&mut app, messages, right, &inner, None),
            refused
        );
        // Into itself, shown in the other pane: nothing happens
        let (messages, _, _) = drop_at(&app, &[&a], on_background);
        assert_eq!(deliver_drop(&mut app, messages, right, &a, None), (None, 0));
    }

    // Into a folder inside it that a link leads to: the operation decides about each item
    hold(&mut app, Modifiers::empty());
    navigate(&mut app, right, tmp.path());
    let on_link = center_of(&app, "link");
    let banana = b.join("banana.txt");
    let (messages, _, _) = drop_at(&app, &[&a, &banana], on_link);
    match deliver_drop(&mut app, messages, right, &link, None).0 {
        Some(Operation::Move { paths, to, .. }) => {
            assert_eq!((paths, to), (vec![a.clone(), banana], link.clone()));
        }
        other => panic!("unexpected {other:?}"),
    }

    // A file of the folder, or the link itself, can still go into the folder inside
    navigate(&mut app, right, &a);
    let avocado = a.join("avocado.txt");
    let (messages, _, _) = drop_at(&app, &[&avocado, &link], on_inner);
    match deliver_drop(&mut app, messages, right, &inner, None).0 {
        Some(Operation::Move { paths, to, .. }) => {
            assert_eq!((paths, to), (vec![avocado, link], inner.clone()));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(a.join("apple.txt").exists() && !inner.join("a").exists());
}

#[test]
fn into_itself_compares_whole_names_and_leaves_links_to_the_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, ab) = (tmp.path().join("a"), tmp.path().join("ab"));
    fs::create_dir_all(a.join("sub")).unwrap();
    fs::create_dir(&ab).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(a.join("sub"), &link).unwrap();
    let cases = [
        (&a, a.join("sub"), true),
        (&a, a.clone(), true),
        (&a, link.clone(), false),
        (&a, ab.clone(), false),
        (&a, tmp.path().to_path_buf(), false),
        // The link itself, not the folder it leads to, would go into that folder
        (&link, a.join("sub"), false),
    ];
    for (path, to, expected) in cases {
        assert_eq!(
            into_itself(std::slice::from_ref(path), &to),
            expected,
            "{path:?} into {to:?}"
        );
    }
}

fn loc(path: &Path) -> Location {
    Location::Path(path.to_path_buf()).normalize()
}

/// Bounds of the items of the tab of `entity`, inside its scrollable.
fn items_bounds(app: &App, entity: Entity) -> Rectangle {
    use iced_test::selector::Candidate;

    let id = scrollable_id(app, entity);
    iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view())
        .find(move |candidate: Candidate<'_>| match candidate {
            Candidate::Scrollable {
                id: Some(found),
                bounds,
                ..
            } if *found == id => Some(bounds),
            _ => None,
        })
        .expect("the pane is shown")
}

/// Centers of the tabs in the tab bar, where files can be dropped, from the left.
fn tab_bar_tabs(app: &App) -> Vec<Point> {
    let (ui, renderer) = window_ui(app);
    let mut tabs: Vec<Point> = destinations(&ui, &renderer)
        .into_iter()
        .filter(|d| d.id == app.tab_drag_id.0 && d.mime_types.iter().any(|m| m == URI_LIST))
        .map(|d| {
            let r = &d.rectangle;
            Point::new((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32)
        })
        .collect();
    tabs.sort_by(|a, b| a.x.total_cmp(&b.x));
    tabs
}

/// Drags data of `mime` from another window along `route`, with the events the
/// compositor sends: leaving one destination and entering the next where they
/// change, and the pointer's motion. Ends with `end`, a drop or leaving the window.
/// Returns what the window reports.
fn drag_over(app: &App, mime: &str, route: &[Point], end: OfferEvent<DndSurface>) -> Vec<Message> {
    let (mut ui, mut renderer) = window_ui(app);
    let destinations = destinations(&ui, &renderer);
    let mut current: Option<u128> = None;
    let mut events = Vec::new();
    for &at in route {
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        let destination = destination_at(&destinations, at, mime);
        let id = destination.as_ref().map(|d| d.id);
        if id != current {
            if current.is_some() {
                events.push(DndEvent::Offer(current, OfferEvent::LeaveDestination));
            }
            if let Some(destination) = destination {
                events.push(DndEvent::Offer(
                    id,
                    OfferEvent::Enter {
                        x,
                        y,
                        mime_types: destination
                            .mime_types
                            .iter()
                            .map(ToString::to_string)
                            .collect(),
                        surface: DndSurface(Arc::new(NoSurface)),
                    },
                ));
            }
            current = id;
        }
        events.push(DndEvent::Offer(current, OfferEvent::Motion { x, y }));
    }
    let end_id = if matches!(end, OfferEvent::Leave) {
        None
    } else {
        current
    };
    events.push(DndEvent::Offer(end_id, end));
    let events: Vec<Event> = events.into_iter().map(Event::Dnd).collect();
    let mut messages = Vec::new();
    let _ = ui.update(
        &events,
        cosmic::iced::mouse::Cursor::Unavailable,
        &mut renderer,
        &mut cosmic::iced::core::clipboard::Null,
        &mut messages,
    );
    messages
}

/// The auto-scroll requests among `messages`: which pane, and how fast.
fn auto_scrolls(messages: &[Message]) -> Vec<(Entity, Option<f32>)> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::TabMessage(Some(e), tab::Message::AutoScroll(speed)) => Some((*e, *speed)),
            _ => None,
        })
        .collect()
}

#[test]
fn drops_from_outside_reach_the_pane_tab_or_folder_under_them_whichever_pane_is_focused() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
    let inbox = b.join("inbox");
    fs::create_dir(&inbox).unwrap();
    // Dragged from another app: neither pane shows it
    let outside = fs::canonicalize(tmp.path()).unwrap().join("outside.txt");
    fs::write(&outside, "outside").unwrap();
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    let third = fs::canonicalize(tmp.path()).unwrap().join("third");
    fs::create_dir(&third).unwrap();
    let _ = app.open_tab(Location::Path(third.clone()), false, None);
    let _ = app.answer();
    let unsplit = app.tab_model.iter().last().unwrap();
    let below = |p: Point| Point::new(p.x, p.y + 200.0);
    let on_inbox = center_of(&app, "inbox");
    let on_left = below(center_of(&app, "avocado.\u{200b}txt"));
    let on_right = below(center_of(&app, "banana.\u{200b}txt"));
    let tabs = tab_bar_tabs(&app);
    assert_eq!(tabs.len(), 2, "one tab for both panes");
    let moved_to = |operation: Option<Operation>| match operation {
        Some(Operation::Move { paths, to, .. }) if paths == [outside.clone()] => to,
        other => panic!("unexpected {other:?}"),
    };

    for focus in [left, right] {
        let _ = app.update(Message::SplitFocus(focus));
        assert!(app.tab_model.is_active(focus));
        // On a folder of a pane, and on the empty area of each pane
        for (at, pane, to) in [
            (on_inbox, right, &inbox),
            (on_left, left, &a),
            (on_right, right, &b),
        ] {
            let (messages, _, _) = drop_at(&app, &[&outside], at);
            let render = (focus == left && to == &inbox).then_some("split-external-drop-hover");
            let (operation, _) = deliver_drop(&mut app, messages, pane, to, render);
            assert_eq!(&moved_to(operation), to, "focus on {focus:?}");
        }
        // On the tab of the panes, which stands for the focused one, and on another tab
        let focused = if focus == left { &a } else { &b };
        for (at, pane, to) in [(tabs[0], focus, focused), (tabs[1], unsplit, &third)] {
            let (messages, _, _) = drop_at(&app, &[&outside], at);
            let drops: Vec<_> = messages
                .into_iter()
                .filter(|m| matches!(m, Message::DndDropTab(..)))
                .collect();
            assert!(
                matches!(drops.as_slice(), [Message::DndDropTab(e, Some(_), DndAction::Move)] if *e == pane),
                "{drops:?}"
            );
            let before = app.pending_operations.len();
            for message in drops {
                let _ = app.update(message);
            }
            assert_eq!(app.pending_operations.len(), before + 1);
            let operation = app.pending_operations.pop_last().map(|(_, (op, _))| op);
            assert_eq!(&moved_to(operation), to, "focus on {focus:?}");
        }
        // The drops changed neither the focus nor the panes
        assert!(app.tab_model.is_active(focus));
        assert_eq!(app.split_panes().unwrap().panes, [left, right]);
        assert_eq!(
            (
                state(&app, left).0.normalize(),
                state(&app, right).0.normalize()
            ),
            (loc(&a), loc(&b))
        );
    }
    // Only queued here: nothing was moved
    assert!(outside.exists() && fs::read_dir(&inbox).unwrap().next().is_none());
}

#[test]
fn files_resting_on_a_tab_show_it_but_passing_over_one_does_not() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let (mut app, left, right) = split_app(&a, &b);
    let _ = app.open_tab(Location::Path(tmp.path().to_path_buf()), false, None);
    let _ = app.answer();
    let third = app
        .tab_model
        .iter()
        .find(|e| ![left, right].contains(e))
        .expect("a third tab");
    let _ = app.update(Message::SplitFocus(left));
    let files = vec![URI_LIST.to_string()];
    // The hover timer runs out while the files are where the test left them
    let rest = |app: &mut App, entity: Entity| {
        if let Some((_, since)) = &mut app.tab_dnd_hover {
            *since = since.checked_sub(tab::HOVER_DURATION).unwrap();
        }
        let _ = app.update(Message::DndHoverTabTimeout(entity));
    };
    let panes = |app: &App| {
        let split = app.split_panes().unwrap();
        (split.panes, split.panes[split.focused])
    };

    // Passing over the third tab on the way to a pane, or dropping on it, keeps the panes
    let _ = app.update(Message::DndEnterTab(third, files.clone()));
    let _ = app.update(Message::DndExitTab);
    rest(&mut app, third);
    assert_eq!(panes(&app), ([left, right], left));
    let _ = app.update(Message::DndEnterTab(third, files.clone()));
    let _ = app.update(Message::DndDropTab(third, None, DndAction::Move));
    rest(&mut app, third);
    assert_eq!(panes(&app), ([left, right], left));

    // Resting on another tab shows it, and resting on the split tab brings both panes back
    let _ = app.update(Message::DndEnterTab(third, files.clone()));
    rest(&mut app, third);
    assert!(app.tab_model.is_active(third) && app.split_panes().is_none());
    let _ = app.update(Message::DndEnterTab(left, files));
    rest(&mut app, left);
    assert_eq!(panes(&app), ([left, right], left));
}

#[test]
fn files_dragged_near_an_edge_scroll_the_pane_under_them_until_they_leave_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    let _ = app.update(Message::SplitFocus(left));
    let (l, r) = (items_bounds(&app, left), items_bounds(&app, right));
    assert!(l.x + l.width <= r.x, "{l:?} {r:?}");
    let near_top = |b: Rectangle| Point::new(b.center_x(), b.y + 2.0);
    let near_bottom = |b: Rectangle| Point::new(b.center_x(), b.y + b.height - 2.0);
    // Over the right pane's location bar
    let above = Point::new(r.center_x(), r.y - 10.0);
    let route = [
        r.center(),
        near_bottom(r),
        r.center(),
        near_top(l),
        near_top(r),
        above,
    ];
    let messages = drag_over(&app, URI_LIST, &route, OfferEvent::Leave);
    let scrolls = auto_scrolls(&messages);
    let directions: Vec<_> = scrolls
        .iter()
        .map(|(e, speed)| (*e, speed.map(f32::signum)))
        .collect();
    assert_eq!(
        directions,
        [
            (right, Some(1.0)),
            (right, None),
            (left, Some(-1.0)),
            (left, None),
            (right, Some(-1.0)),
            (right, None),
        ]
    );
    assert!(scrolls.iter().all(|(_, s)| s.is_none_or(|s| s.abs() > 6.0)));

    // The window scrolls the pane under the files, though the other has the focus
    let mut seen = Vec::new();
    for message in messages {
        let scroll = matches!(message, Message::TabMessage(_, tab::Message::AutoScroll(_)));
        let _ = app.update(message);
        if scroll {
            seen.push(app.auto_scroll.map(|(e, speed)| (e, speed.signum())));
        }
    }
    assert_eq!(
        seen,
        [
            Some((right, 1)),
            None,
            Some((left, -1)),
            None,
            Some((right, -1)),
            None,
        ]
    );
    assert!(app.tab_model.is_active(left));

    // Leaving one pane's edge does not stop the other one scrolling
    let _ = app.update(Message::TabMessage(
        Some(right),
        tab::Message::AutoScroll(Some(5.0)),
    ));
    let _ = app.update(Message::TabMessage(
        Some(left),
        tab::Message::AutoScroll(None),
    ));
    assert_eq!(app.auto_scroll, Some((right, 50)));

    // A drop at the edge stops the scrolling and reaches the pane under it
    let messages = drag_over(&app, URI_LIST, &[near_bottom(r)], OfferEvent::Drop);
    assert_eq!(
        auto_scrolls(&messages)
            .into_iter()
            .map(|(e, s)| (e, s.is_some()))
            .collect::<Vec<_>>(),
        [(right, true), (right, false)]
    );
    assert!(
        messages.iter().any(|m| matches!(
            m,
            Message::TabMessage(Some(e), tab::Message::DndEnter(l))
                if *e == right && l.normalize() == loc(&b)
        )),
        "{messages:?}"
    );

    // A dragged tab does not scroll the panes
    let tab_drag = drag_over(
        &app,
        "x-astrofarer/tab-dnd",
        &[near_bottom(r), near_top(l)],
        OfferEvent::Leave,
    );
    assert_eq!(auto_scrolls(&tab_drag), []);

    // Closing the scrolling pane stops the timer
    let _ = app.update(Message::TabClose(Some(right)));
    let _ = app.update(Message::ScrollTab(right, 50));
    assert_eq!(app.auto_scroll, None);
}

#[test]
fn folders_scrolled_partly_out_of_view_take_no_drops_beside_the_items() {
    use cosmic::iced::core::widget::operation::scrollable::scroll_to;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    // Enough folders for the pane to scroll
    for i in 0..40 {
        fs::create_dir(b.join(format!("folder {i:02}"))).unwrap();
    }
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    let _ = app.update(Message::SplitFocus(left));
    let items = items_bounds(&app, right);
    let id = scrollable_id(&app, right);
    let (mut clipped_top, mut clipped_bottom) = (false, false);
    for offset in (0..=60).step_by(5) {
        let (mut ui, renderer) = window_ui(&app);
        ui.operate(
            &renderer,
            &mut scroll_to(
                id.clone(),
                AbsoluteOffset {
                    x: None,
                    y: Some(offset as f32),
                },
            ),
        );
        let top = f64::from(items.y);
        let bottom = top + f64::from(items.height);
        for destination in destinations(&ui, &renderer) {
            let r = &destination.rectangle;
            let in_pane = r.x >= f64::from(items.x) - 0.5
                && r.x + r.width <= f64::from(items.x + items.width) + 0.5;
            if !in_pane || r.height >= f64::from(items.height) {
                continue;
            }
            // Nothing reaches out of the items, over the location bar or the status bar
            assert!(
                !(r.y < top - 0.01 && r.y + r.height > top),
                "{offset}: {r:?} crosses the top of {items:?}"
            );
            assert!(
                !(r.y < bottom && r.y + r.height > bottom + 0.01),
                "{offset}: {r:?} crosses the bottom of {items:?}"
            );
            clipped_top |= (r.y - top).abs() < 0.01;
            clipped_bottom |= (r.y + r.height - bottom).abs() < 0.01;
        }
    }
    // Some folders were cut at each edge
    assert!(clipped_top && clipped_bottom);
}

/// Ends the window's borrow of the app, so the app can take what it reported.
fn drop_ui(ui: WindowUi<'_>) {
    let _ = ui.into_cache();
}

/// Sends `events` to the window as one batch and returns what it reports.
fn send(
    ui: &mut WindowUi<'_>,
    renderer: &mut cosmic::Renderer,
    events: Vec<Event>,
) -> Vec<Message> {
    let mut messages = Vec::new();
    let _ = ui.update(
        &events,
        cosmic::iced::mouse::Cursor::Unavailable,
        renderer,
        &mut cosmic::iced::core::clipboard::Null,
        &mut messages,
    );
    messages
}

#[test]
fn a_drop_after_edge_scrolling_reaches_the_folder_now_under_the_files() {
    use cosmic::iced::core::widget::operation::scrollable::scroll_to;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (_tmp, a, b) = folders();
    let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
    for i in 0..40 {
        fs::create_dir(b.join(format!("folder {i:02}"))).unwrap();
    }
    let (mut app, left, right) = split_app(&a, &b);
    unscroll(&mut app, [left, right]);
    let _ = app.update(Message::SplitFocus(left));
    let items = items_bounds(&app, right);
    // In the bottom edge of the right pane, which scrolls down. Not over the last row: the one
    // below it is only built once the scrolled pane is drawn anew, which this test does not do.
    let at = Point::new(items.x + 60.0, items.y + items.height - 25.0);
    let (x, y) = (f64::from(at.x), f64::from(at.y));
    let offer = |id: u128, offer| Event::Dnd(DndEvent::Offer(Some(id), offer));
    let entered = |messages: &[Message]| -> Vec<Location> {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::TabMessage(Some(e), tab::Message::DndEnter(l)) if *e == right => {
                    Some(l.normalize())
                }
                _ => None,
            })
            .collect()
    };
    let folder = |i: usize| loc(&b.join(format!("folder {i:02}")));

    for redraw in [true, false] {
        let (mut ui, mut renderer) = window_ui(&app);
        let registered = destinations(&ui, &renderer);
        let picked = destination_at(&registered, at, URI_LIST).expect("a destination");
        // One row: the distance between the tops of two folders in the right pane
        let mut tops: Vec<f64> = registered
            .iter()
            .filter(|d| {
                let r = &d.rectangle;
                r.x >= f64::from(items.x) && r.height < f64::from(items.height) / 2.0
            })
            .map(|d| d.rectangle.y)
            .collect();
        tops.sort_by(f64::total_cmp);
        tops.dedup();
        let row = (tops[2] - tops[1]) as f32;

        let messages = send(
            &mut ui,
            &mut renderer,
            vec![
                offer(
                    picked.id,
                    OfferEvent::Enter {
                        x,
                        y,
                        mime_types: vec![URI_LIST.to_string()],
                        surface: DndSurface(Arc::new(NoSurface)),
                    },
                ),
                offer(picked.id, OfferEvent::SelectedAction(DndAction::Copy)),
                offer(picked.id, OfferEvent::Motion { x, y }),
            ],
        );
        assert!(
            matches!(auto_scrolls(&messages).as_slice(), [(e, Some(s))] if *e == right && *s > 0.0),
            "{messages:?}"
        );
        let [before] = <[Location; 1]>::try_from(entered(&messages)).unwrap();
        let index = (0..40)
            .find(|&i| folder(i) == before)
            .expect("over a folder");

        // The auto-scroll moves the items one row up under the files held still
        ui.operate(
            &renderer,
            &mut scroll_to(
                scrollable_id(&app, right),
                AbsoluteOffset {
                    x: None,
                    y: Some(row),
                },
            ),
        );
        if redraw {
            // The highlight moves to the folder now under the files before the drop
            let now = std::time::Instant::now();
            let messages = send(
                &mut ui,
                &mut renderer,
                vec![Event::Window(cosmic::iced::window::Event::RedrawRequested(
                    now,
                ))],
            );
            assert!(
                messages.iter().any(|m| matches!(m,
                        Message::TabMessage(Some(e), tab::Message::DndLeave(l))
                            if *e == right && l.normalize() == before)),
                "{messages:?}"
            );
            assert_eq!(entered(&messages), [folder(index + 1)]);
        }
        // The compositor still delivers to the folder it picked before the scroll
        let data = format!(
            "{}\r\n",
            url::Url::from_file_path(a.join("apple.txt")).unwrap()
        );
        let messages = send(
            &mut ui,
            &mut renderer,
            vec![
                offer(picked.id, OfferEvent::Drop),
                offer(
                    picked.id,
                    OfferEvent::Data {
                        data: data.into_bytes(),
                        mime_type: URI_LIST.to_string(),
                    },
                ),
            ],
        );
        let drops: Vec<_> = messages
            .into_iter()
            .filter(|m| matches!(m, Message::TabMessage(_, tab::Message::Drop(_))))
            .collect();
        let [drop] = <[Message; 1]>::try_from(drops).expect("one drop");
        drop_ui(ui);
        assert!(
            matches!(&drop, Message::TabMessage(Some(e), tab::Message::Drop(Some((l, _))))
                    if *e == right && l.normalize() == folder(index + 1)),
            "{drop:?} instead of folder {}",
            index + 1
        );
        let _ = app.update(drop);
        match app.pending_operations.pop_last().map(|(_, (op, _))| op) {
            Some(Operation::Copy { paths, to, .. }) => {
                assert_eq!(
                    (paths, loc(&to)),
                    (vec![a.join("apple.txt")], folder(index + 1))
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
/// Files of two folders to compare, with times an hour apart: `newer.txt` is
/// newer on the left, `size.txt` differs in size, `kind` is a file on the
/// left and a folder on the right, and `docs` and `same.txt` are alike.
fn compared_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
    let now = time::SystemTime::now();
    let write = |dir: &Path, name: &str, contents: &str, age: u64| {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(age))
            .unwrap();
    };
    for dir in [&a, &b] {
        write(dir, "same.txt", "same", 100);
        fs::create_dir_all(dir.join("docs")).unwrap();
    }
    write(&a, "only-left.txt", "left", 100);
    write(&b, "only-right.txt", "right", 100);
    write(&a, "newer.txt", "new", 100);
    write(&b, "newer.txt", "old", 3700);
    write(&a, "size.txt", "short", 100);
    write(&b, "size.txt", "much longer", 100);
    write(&a, "kind", "file", 100);
    fs::create_dir_all(b.join("kind")).unwrap();
    (tmp, a, b)
}

/// Every entry below `dir` with its kind, size, contents (a link's target) and modification time.
fn tree(dir: &Path) -> Vec<(PathBuf, bool, u64, Vec<u8>, time::SystemTime)> {
    let mut entries = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let contents = if metadata.is_dir() {
                pending.push(path.clone());
                Vec::new()
            } else if metadata.is_symlink() {
                std::os::unix::ffi::OsStringExt::into_vec(
                    fs::read_link(&path).unwrap().into_os_string(),
                )
            } else {
                fs::read(&path).unwrap()
            };
            let modified = metadata.modified().unwrap();
            entries.push((path, metadata.is_dir(), metadata.len(), contents, modified));
        }
    }
    entries.sort();
    entries
}

/// The marked entries of the pane showing `entity`, by name, or `None` while
/// the panes are not compared.
fn marks(app: &App, entity: Entity) -> Option<Vec<(String, Difference)>> {
    let split = app.split_panes()?;
    let differences = app.split_differences(split)[split.pane_of(entity)?].clone()?;
    let tab = app.tab_model.data::<Tab>(entity).unwrap();
    let mut marks: Vec<_> = tab
        .items_opt()
        .unwrap()
        .iter()
        .map(|item| item.name.clone())
        .zip(differences.iter().copied())
        .filter(|(_, difference)| difference.any())
        .collect();
    marks.sort_by(|a, b| a.0.cmp(&b.0));
    Some(marks)
}

fn press_compare(app: &mut App) {
    press(app, Modifiers::SHIFT, Key::Named(Named::F2), Code::F2);
}

#[test]
fn compare_folders_marks_one_sided_newer_and_resized_files_without_changing_them() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = compared_folders();
    let before = tree(tmp.path());

    // Without a split view there is nothing to compare with
    let mut single = app_in(&a);
    press_compare(&mut single);
    assert_eq!(single.split_panes(), None);

    let (mut app, left, right) = split_app(&a, &b);
    for entity in [left, right] {
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.scroll_opt = None;
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = false;
        }
    }
    let _ = app.update(Message::SplitFocus(left));
    assert_eq!((marks(&app, left), marks(&app, right)), (None, None));
    save_window(&app, "compare-off");

    press_compare(&mut app);
    assert!(app.split_panes().unwrap().compare);
    let one_sided = Difference {
        one_sided: true,
        ..Difference::default()
    };
    let newer = Difference {
        newer: true,
        ..Difference::default()
    };
    let size = Difference {
        size_differs: true,
        ..Difference::default()
    };
    let left_marks = vec![
        ("kind".to_owned(), one_sided),
        ("newer.txt".to_owned(), newer),
        ("only-left.txt".to_owned(), one_sided),
        ("size.txt".to_owned(), size),
    ];
    let right_marks = vec![
        ("kind".to_owned(), one_sided),
        ("only-right.txt".to_owned(), one_sided),
        ("size.txt".to_owned(), size),
    ];
    assert_eq!(marks(&app, left), Some(left_marks.clone()));
    assert_eq!(marks(&app, right), Some(right_marks.clone()));
    save_window(&app, "compare-on-list");

    // A selected file keeps its highlight; the grid view marks names and says why
    select(&mut app, left, "newer.txt");
    app.tab_model.data_mut::<Tab>(right).unwrap().config.view = tab::View::Grid;
    save_window(&app, "compare-on-grid-and-selected");
    app.tab_model.data_mut::<Tab>(right).unwrap().config.view = tab::View::List;

    assert_eq!(tree(tmp.path()), before, "comparing changed no file");

    // Changes to a pane's listing are compared at once
    fs::write(b.join("only-left.txt"), "left").unwrap();
    scan(&mut app, right);
    assert_eq!(
        marks(&app, left).unwrap().len(),
        left_marks.len() - 1,
        "only-left.txt has a match after the right pane is listed again"
    );
    fs::remove_file(b.join("only-left.txt")).unwrap();
    scan(&mut app, right);
    let before = tree(tmp.path());

    // The marks go with their pane when the sides are swapped
    press_swap(&mut app);
    assert!(app.split_panes().unwrap().compare);
    assert_eq!(marks(&app, left), Some(left_marks));
    assert_eq!(marks(&app, right), Some(right_marks));

    press_compare(&mut app);
    assert!(!app.split_panes().unwrap().compare);
    assert_eq!((marks(&app, left), marks(&app, right)), (None, None));

    // Closing the split ends the comparison; a new split starts without it
    press_compare(&mut app);
    let _ = app.update_and_answer(Message::SplitToggle);
    assert_eq!(app.split_panes(), None);
    let _ = app.update_and_answer(Message::SplitToggle);
    assert!(!app.split_panes().expect("split view is on").compare);

    assert_eq!(tree(tmp.path()), before, "comparing changed no file");
}

/// Runs `task` to its end and returns the app messages it sent.
fn run_task(runtime: &tokio::runtime::Runtime, task: Task<Message>) -> Vec<Message> {
    use cosmic::iced::futures::StreamExt;
    let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
        return Vec::new();
    };
    let mut messages = Vec::new();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(action) = actions.next().await {
                if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) = action
                {
                    messages.push(message);
                }
            }
        })
        .await
        .expect("the task did not finish");
    });
    messages
}

fn selected_names(app: &App, entity: Entity) -> Vec<String> {
    let mut names = state(app, entity).2;
    names.sort();
    names
}

/// Two folders whose `differs.bin` have the same size and time but other
/// bytes, `same.bin` alike, `newer.txt` alike but newer on the left,
/// `size.txt` of other sizes, and a file found on one side only each.
fn equal_size_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
    let now = time::SystemTime::now();
    let write = |dir: &Path, name: &str, contents: &[u8], age: u64| {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(age))
            .unwrap();
    };
    let mut bytes = vec![7u8; 4096];
    write(&a, "differs.bin", &bytes, 100);
    write(&a, "same.bin", &bytes, 100);
    write(&b, "same.bin", &bytes, 100);
    bytes[4000] = 8;
    write(&b, "differs.bin", &bytes, 100);
    write(&a, "newer.txt", b"same", 100);
    write(&b, "newer.txt", b"same", 3700);
    write(&a, "size.txt", b"short", 100);
    write(&b, "size.txt", b"much longer", 100);
    write(&a, "only-left.txt", b"left", 100);
    write(&b, "only-right.txt", b"right", 100);
    (tmp, a, b)
}

fn content_run_cancel(app: &App) -> Arc<std::sync::atomic::AtomicBool> {
    app.content_run
        .as_ref()
        .expect("a byte comparison runs")
        .cancel
        .clone()
}

#[test]
fn compare_contents_finds_equal_sized_files_with_other_bytes_and_can_be_cancelled() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = equal_size_folders();
    let before = tree(tmp.path());
    let (mut app, left, right) = split_app(&a, &b);
    for entity in [left, right] {
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.scroll_opt = None;
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = false;
        }
    }
    let _ = app.update(Message::SplitFocus(left));
    let content = Difference {
        content_differs: true,
        ..Difference::default()
    };
    let one_sided = Difference {
        one_sided: true,
        ..Difference::default()
    };
    let newer = Difference {
        newer: true,
        ..Difference::default()
    };
    let size = Difference {
        size_differs: true,
        ..Difference::default()
    };

    // The listing alone cannot tell differs.bin apart
    press_compare(&mut app);
    let unread_left = vec![
        ("newer.txt".to_owned(), newer),
        ("only-left.txt".to_owned(), one_sided),
        ("size.txt".to_owned(), size),
    ];
    let unread_right = vec![
        ("only-right.txt".to_owned(), one_sided),
        ("size.txt".to_owned(), size),
    ];
    assert_eq!(marks(&app, left), Some(unread_left.clone()));
    assert_eq!(marks(&app, right), Some(unread_right.clone()));

    // Comparing the bytes shows its progress in a dialog that cancels it
    let task = app.update(Action::SplitCompareContents.message(None));
    assert!(matches!(
        app.dialog_pages.front(),
        Some(DialogPage::CompareContents)
    ));
    let run = app.content_run.as_ref().unwrap();
    assert_eq!(
        (run.done, run.total),
        (0, 3),
        "differs.bin, newer.txt and same.bin"
    );
    let cancel = content_run_cancel(&app);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(640.0, 360.0),
        app.dialog().expect("the progress dialog"),
    );
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(dir).join("compare-contents-progress.png"))
            .expect("write the dialog render");
    }
    let at = ui
        .find("Cancel")
        .expect("a Cancel button")
        .bounds()
        .center();
    ui.point_at(at);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
    let _ = ui.simulate(iced_test::simulator::click());
    let messages: Vec<Message> = ui.into_messages().collect();
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::DialogCancel)),
        "{messages:?}"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    assert!(app.content_run.is_none());
    assert!(app.dialog_pages.front().is_none());

    // The cancelled comparison reads no pair, and what it sends after is dropped
    let messages = run_task(&runtime, task);
    assert!(
        !messages
            .iter()
            .any(|message| matches!(message, Message::SplitContentsCompared(..))),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::SplitContentsDone(_))),
        "{messages:?}"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert!(app.content_verdicts.is_empty());
    assert_eq!(marks(&app, left), Some(unread_left.clone()));

    // Run again, it compares every pair and closes its dialog when done
    let task = app.update(Action::SplitCompareContents.message(None));
    assert_eq!(app.content_run.as_ref().unwrap().total, 3);
    let messages = run_task(&runtime, task);
    for message in messages {
        let _ = app.update(message);
    }
    assert!(app.content_run.is_none());
    assert!(app.dialog_pages.front().is_none());
    let mut found: Vec<_> = app
        .content_verdicts
        .iter()
        .map(|(pair, differs)| {
            let name = pair.paths()[0].file_name().unwrap().to_owned();
            (name.to_string_lossy().into_owned(), *differs)
        })
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            ("differs.bin".to_owned(), true),
            ("newer.txt".to_owned(), false),
            ("same.bin".to_owned(), false),
        ]
    );
    let mut read_left = unread_left.clone();
    read_left.insert(0, ("differs.bin".to_owned(), content));
    let mut read_right = unread_right.clone();
    read_right.insert(0, ("differs.bin".to_owned(), content));
    assert_eq!(marks(&app, left), Some(read_left.clone()));
    assert_eq!(marks(&app, right), Some(read_right.clone()));
    save_window(&app, "compare-contents-marked");

    // Pairs already compared are not read again
    let _ = app.update(Action::SplitCompareContents.message(None));
    assert!(app.content_run.is_none());
    assert!(app.dialog_pages.front().is_none());

    // Changed entries are selected on either side; the selection replaces the old one
    select(&mut app, left, "same.bin");
    let _ = app.update(Action::SplitSelectChanged.message(None));
    assert_eq!(
        selected_names(&app, left),
        ["differs.bin", "newer.txt", "only-left.txt", "size.txt"]
    );
    assert_eq!(
        selected_names(&app, right),
        ["differs.bin", "only-right.txt", "size.txt"]
    );
    save_window(&app, "compare-contents-selected");

    // The sides keep their verdicts when swapped
    press_swap(&mut app);
    assert_eq!(marks(&app, left), Some(read_left));
    assert_eq!(marks(&app, right), Some(read_right));
    press_swap(&mut app);

    // Ending the comparison forgets the verdicts
    press_compare(&mut app);
    assert!(app.content_verdicts.is_empty());
    press_compare(&mut app);
    assert_eq!(marks(&app, left), Some(unread_left));

    // Closing the split cancels a running comparison and its dialog
    let task = app.update(Action::SplitCompareContents.message(None));
    let cancel = content_run_cancel(&app);
    let _ = app.update_and_answer(Message::SplitToggle);
    assert_eq!(app.split_panes(), None);
    assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    assert!(app.content_run.is_none());
    assert!(app.dialog_pages.front().is_none());
    for message in run_task(&runtime, task) {
        let _ = app.update(message);
    }
    assert!(app.content_verdicts.is_empty());

    assert_eq!(tree(tmp.path()), before, "comparing changed no file");
}

/// Performs the pending operation with this id as the app would, answering
/// each question about replacing an entry with what `answer` gives for its
/// name, and returns the names asked about.
fn perform_answering(
    app: &mut App,
    id: u64,
    answer: impl Fn(&str) -> ReplaceResult,
) -> Vec<String> {
    let (operation, controller) = app.pending_operations[&id].clone();
    let (questions, done) = perform_operation(operation, controller, answer);
    let _ = app.update(Message::PendingComplete(
        id,
        done.expect("the copy succeeds"),
    ));
    questions
}

/// Performs `operation`, answering each question about replacing an entry
/// with what `answer` gives for its name, and returns the names asked about
/// and how it ended.
fn perform_operation(
    operation: Operation,
    controller: Controller,
    mut answer: impl FnMut(&str) -> ReplaceResult,
) -> (
    Vec<String>,
    Result<crate::operation::OperationSelection, crate::operation::OperationError>,
) {
    let (tx, mut asked) = cosmic::iced::futures::channel::mpsc::channel(1);
    let performed = std::thread::spawn(move || {
        compio::runtime::Runtime::new().unwrap().block_on(async {
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            operation.perform(&tx, controller).await
        })
    });
    let started = Instant::now();
    let mut questions = Vec::new();
    while !performed.is_finished() {
        if let Ok(Message::DialogPush(DialogPage::Replace { to, tx, .. }, _)) = asked.try_recv() {
            questions.push(to.name.clone());
            tx.try_send(answer(&to.name)).unwrap();
        }
        assert!(started.elapsed() < Duration::from_secs(30), "stuck");
        std::thread::sleep(Duration::from_millis(2));
    }
    let done = performed.join().unwrap();
    questions.sort();
    (questions, done)
}

/// Clicks `text` in the dialog and returns what that sends.
fn click_dialog(app: &App, text: &str) -> Vec<Message> {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(800.0, 600.0),
        app.dialog().expect("a dialog"),
    );
    let at = ui
        .find(text.to_owned())
        .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
        .bounds()
        .center();
    ui.point_at(at);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
    let _ = ui.simulate(iced_test::simulator::click());
    ui.into_messages().collect()
}

#[test]
fn move_retry_replace_dialog_shows_targets_and_completes_with_enter() {
    use crate::operation::destination::{Stage, fault::Disconnect};
    use cosmic::iced::core::renderer::Headless;
    use cosmic::iced::futures::StreamExt;
    use iced_test::runtime::{UserInterface, user_interface};
    use std::os::unix::fs::{MetadataExt, symlink};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("src/folder");
    let dst = tmp.path().join("dst");
    let to = dst.join("folder");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    fs::write(tmp.path().join("referent.txt"), "original content").unwrap();
    let target = Path::new("../../referent.txt");
    let source = from.join("link.txt");
    let destination = to.join("link.txt");
    symlink(target, &source).unwrap();
    let operation = Operation::Move {
        paths: vec![from.clone()],
        to: dst.clone(),
        cross_device_copy: false,
        verify: false,
    };
    let start = |operation: Operation| {
        let (tx, rx) = cosmic::iced::futures::channel::mpsc::channel(1);
        let performed = std::thread::spawn(move || {
            compio::runtime::Runtime::new().unwrap().block_on(async {
                let tx = Arc::new(tokio::sync::Mutex::new(tx));
                operation.perform(&tx, Controller::default()).await
            })
        });
        (performed, rx)
    };
    let interrupted = Disconnect::at(Stage::Save, &dst);
    let (first, asked) = start(operation.clone());
    drop(asked);
    assert!(first.join().unwrap().is_err() && interrupted.happened());
    drop(interrupted);
    assert_eq!(fs::read_link(&source).unwrap(), target);
    assert_eq!(fs::read_link(&destination).unwrap(), target);
    let inode = fs::symlink_metadata(&destination).unwrap().ino();

    let (retry, mut asked) = start(operation);
    let started = Instant::now();
    let question = loop {
        if let Ok(question) = asked.try_recv() {
            break question;
        }
        assert!(!retry.is_finished(), "retry ended before offering Replace");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "no Replace dialog"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let Message::DialogPush(
        DialogPage::Replace {
            ref from, ref to, ..
        },
        Some(ref focus),
    ) = question
    else {
        panic!("expected a Replace dialog with keyboard focus: {question:?}");
    };
    assert_eq!(from.path_opt(), Some(&source));
    assert_eq!(to.path_opt(), Some(&destination));
    assert_eq!(*focus, *REPLACE_BUTTON_ID);

    let frame = Size::new(860.0, 600.0);
    let artifacts = std::env::var_os("KTASK_ARTIFACT_DIR").map(PathBuf::from);
    if let Some(dir) = &artifacts {
        // Reconstruct the former Replace view using the same conflict entries.
        let mut before = question.clone();
        let Message::DialogPush(
            DialogPage::Replace {
                from_link_target,
                to_link_target,
                ..
            },
            _,
        ) = &mut before
        else {
            unreachable!();
        };
        *from_link_target = None;
        *to_link_target = None;
        let mut baseline = app_in(&dst);
        baseline.core.set_main_window_id(Some(window::Id::unique()));
        let _ = baseline.update(before);
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            frame,
            baseline.dialog().unwrap(),
        )
        .snapshot(&cosmic::Theme::dark())
        .unwrap()
        .matches_image(dir.join("replace-dialog-before.png"))
        .unwrap();
    }

    let mut app = app_in(&dst);
    app.core.set_main_window_id(Some(window::Id::unique()));
    let focused = app.update(question);
    let mut preview = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        frame,
        app.dialog().unwrap(),
    );
    assert!(
        preview
            .find(fl!(
                "replace-link-target",
                path = target.display().to_string()
            ))
            .is_ok()
    );
    if let Some(dir) = &artifacts {
        preview
            .snapshot(&cosmic::Theme::dark())
            .unwrap()
            .matches_image(dir.join("replace-dialog-after.png"))
            .unwrap();
    }
    drop(preview);

    let mut renderer =
        iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .unwrap();
    let mut ui = UserInterface::build(
        app.dialog().unwrap(),
        frame,
        user_interface::Cache::default(),
        &mut renderer,
    );
    let mut actions = cosmic::iced::runtime::task::into_stream(focused).unwrap();
    runtime.block_on(async {
        while let Some(action) = actions.next().await {
            if let cosmic::iced::runtime::Action::Widget(mut operation) = action {
                ui.operate(&renderer, operation.as_mut());
            }
        }
    });
    let messages = send(
        &mut ui,
        &mut renderer,
        vec![iced_test::simulator::press_key(Named::Enter, None)],
    );
    drop_ui(ui);
    assert!(
        messages.iter().any(|message| matches!(
            message,
            Message::ReplaceResult(ReplaceResult::Replace(false))
        )),
        "{messages:?}"
    );
    for message in messages {
        let task = app.update(message);
        let _ = run_task(&runtime, task);
    }
    assert!(app.dialog_pages.front().is_none());
    drop(app);
    retry.join().unwrap().unwrap();

    assert!(!source.exists());
    assert!(!tmp.path().join("src/folder").exists());
    assert_eq!(fs::read_link(&destination).unwrap(), target);
    assert_eq!(fs::symlink_metadata(&destination).unwrap().ino(), inode);
    assert_eq!(
        fs::read_to_string(&destination).unwrap(),
        "original content"
    );
    assert_eq!(fs::read_dir(dst.join("folder")).unwrap().count(), 1);
}

#[test]
fn sync_preview_shows_direction_and_targets_and_cancelling_changes_nothing() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
    let now = time::SystemTime::now();
    let write = |path: PathBuf, contents: &str, age: u64| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(age))
            .unwrap();
    };
    for dir in [&a, &b] {
        write(dir.join("same.txt"), "same", 100);
    }
    write(a.join("only-left.txt"), "left", 100);
    write(a.join("new-folder/inner.txt"), "inner", 100);
    write(a.join("unselected.txt"), "left", 100);
    write(b.join("only-right.txt"), "right", 100);
    write(a.join("newer.txt"), "new", 100);
    write(b.join("newer.txt"), "old", 3700);
    write(a.join("older.txt"), "old", 3700);
    write(b.join("older.txt"), "newer and longer", 100);
    write(a.join("size.txt"), "short", 100);
    write(b.join("size.txt"), "much longer", 100);
    let (left_before, right_before) = (tree(&a), tree(&b));

    let (mut app, left, right) = split_app(&a, &b);
    let _ = app.update(Message::SplitFocus(left));
    // The changed entries of both panes, the left's unselected.txt left
    // out and its alike same.txt added
    let _ = app.update(Action::SplitSelectChanged.message(None));
    let tab = app.tab_model.data_mut::<Tab>(left).unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        match item.name.as_str() {
            "unselected.txt" => item.state.selected = false,
            "same.txt" => item.state.selected = true,
            _ => {}
        }
    }

    // The preview goes from the focused pane to the other, with the
    // selected differences only; the right pane's selection is not copied
    let _ = app.update(Action::SplitSyncPreview.message(None));
    let Some(DialogPage::SyncPreview(plan)) = app.dialog_pages.front().cloned() else {
        panic!("no preview: {:?}", app.dialog_pages.front());
    };
    assert_eq!(Location::Path(plan.from.clone()), state(&app, left).0);
    assert_eq!(Location::Path(plan.to.clone()), state(&app, right).0);
    let entries: Vec<_> = plan
        .entries
        .iter()
        .map(|entry| (entry.relative.to_str().unwrap(), entry.action))
        .collect();
    assert_eq!(
        entries,
        [
            ("new-folder", compare::SyncAction::New),
            ("newer.txt", compare::SyncAction::Replace),
            ("older.txt", compare::SyncAction::ReplaceNewer),
            ("only-left.txt", compare::SyncAction::New),
            ("size.txt", compare::SyncAction::Replace),
        ]
    );
    assert!(app.split_panes().unwrap().compare, "the panes show why");

    // It says which way and where each entry goes
    let (from, to) = (
        plan.from.display().to_string(),
        plan.to.display().to_string(),
    );
    let body = format!(
        "{}\n\n{}",
        fl!(
            "sync-preview-direction",
            count = 5,
            from = from.clone(),
            to = to.clone()
        ),
        fl!("sync-preview-kept", to = to.clone())
    );
    let plain: String = body
        .chars()
        .filter(|c| !matches!(c, '\u{2068}' | '\u{2069}'))
        .collect();
    assert!(plain.contains(&format!("from {from} to {to}.")), "{plain}");
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(800.0, 600.0),
        app.dialog().expect("the preview"),
    );
    for text in [
        body.as_str(),
        "new-folder",
        "older.txt",
        "only-left.txt",
        &fl!("sync-new"),
        &fl!("sync-replace"),
        &fl!("sync-replace-newer"),
    ] {
        assert!(ui.find(text.to_owned()).is_ok(), "{text:?} is not shown");
    }
    for text in ["same.txt", "unselected.txt", "only-right.txt"] {
        assert!(ui.find(text.to_owned()).is_err(), "{text:?} is shown");
    }
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the preview")
            .matches_image(PathBuf::from(dir).join("sync-preview.png"))
            .expect("write the preview render");
    }
    drop(ui);

    // Cancelling closes it and copies nothing
    let messages = click_dialog(&app, &fl!("cancel"));
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, Message::DialogCancel)),
        "{messages:?}"
    );
    for message in messages {
        let _ = app.update(message);
    }
    assert!(app.dialog_pages.front().is_none());
    assert!(app.pending_operations.is_empty());
    assert_eq!(tree(&a), left_before, "cancelling changed nothing");
    assert_eq!(tree(&b), right_before, "cancelling changed nothing");

    // Confirmed, it copies into the other pane's folder and asks before
    // replacing, as any copy does; the newer file there is kept
    let _ = app.update(Action::SplitSyncPreview.message(None));
    let id = app.pending_operation_id;
    // The tasks own the copy's controller; dropping them would cancel it
    let _queued: Vec<_> = click_dialog(&app, &fl!("copy"))
        .into_iter()
        .map(|message| app.update(message))
        .collect();
    assert!(app.dialog_pages.front().is_none());
    let Some((Operation::Copy { paths, to, .. }, _)) = app.pending_operations.get(&id) else {
        panic!("no copy: {:?}", app.pending_operations.keys());
    };
    assert_eq!(to, &plan.to);
    assert_eq!(paths.len(), 5);
    assert_eq!(app.pending_operations.len(), 1);
    let asked = perform_answering(&mut app, id, |name| {
        if name == "older.txt" {
            ReplaceResult::Skip(false)
        } else {
            ReplaceResult::Replace(false)
        }
    });
    assert_eq!(asked, ["newer.txt", "older.txt", "size.txt"]);

    assert_eq!(tree(&a), left_before, "the source is unchanged");
    let read = |name: &str| fs::read_to_string(b.join(name)).unwrap();
    assert_eq!(read("only-left.txt"), "left");
    assert_eq!(read("new-folder/inner.txt"), "inner");
    assert_eq!(read("newer.txt"), "new");
    assert_eq!(read("size.txt"), "short");
    assert!(!b.join("unselected.txt").exists());
    // Entries of the destination only, alike or kept by the answer survive
    let right_after = tree(&b);
    for kept in ["only-right.txt", "same.txt", "older.txt"] {
        let entry = |entries: &[(PathBuf, bool, u64, Vec<u8>, time::SystemTime)]| {
            entries
                .iter()
                .find(|entry| entry.0 == b.join(kept))
                .cloned()
        };
        assert!(entry(&right_before).is_some());
        assert_eq!(entry(&right_after), entry(&right_before), "{kept}");
    }

    // With no selected difference there is nothing to preview
    let tab = app.tab_model.data_mut::<Tab>(left).unwrap();
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.name == "same.txt";
    }
    let _ = app.update(Action::SplitSyncPreview.message(None));
    assert!(app.dialog_pages.front().is_none());
}

#[test]
fn sync_preview_does_not_promise_a_file_over_a_folder_or_a_folder_over_a_file() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
    fs::create_dir_all(a.join("folder-here/inner")).unwrap();
    fs::write(a.join("file-here"), "file").unwrap();
    fs::write(a.join("only-left.txt"), "left").unwrap();
    // A link to a folder is copied over a file as a link, so it is a replacement
    fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("elsewhere"), a.join("current")).unwrap();
    fs::create_dir_all(b.join("file-here")).unwrap();
    fs::write(b.join("current"), "file").unwrap();
    fs::write(b.join("folder-here"), "file").unwrap();
    let (left_before, right_before) = (tree(&a), tree(&b));

    let (mut app, left, right) = split_app(&a, &b);
    let select = |app: &mut App, pane, names: &[&str]| {
        let tab = app.tab_model.data_mut::<Tab>(pane).unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = names.contains(&item.name.as_str());
        }
    };
    let preview = |app: &mut App| {
        let _ = app.update(Action::SplitSyncPreview.message(None));
        let Some(DialogPage::SyncPreview(plan)) = app.dialog_pages.front().cloned() else {
            panic!("no preview: {:?}", app.dialog_pages.front());
        };
        plan
    };
    let entries = |plan: &compare::SyncPlan| -> Vec<_> {
        plan.entries
            .iter()
            .map(|entry| (entry.relative.to_str().unwrap().to_owned(), entry.action))
            .collect()
    };

    // A file over a folder and a folder over a file are shown as not copied
    // and are not counted; the other entry is still a copy
    let _ = app.update(Message::SplitFocus(left));
    select(
        &mut app,
        left,
        &["current", "file-here", "folder-here", "only-left.txt"],
    );
    let plan = preview(&mut app);
    assert_eq!(
        entries(&plan),
        [
            ("current".to_owned(), compare::SyncAction::Replace),
            ("file-here".to_owned(), compare::SyncAction::FolderInTheWay),
            ("folder-here".to_owned(), compare::SyncAction::FileInTheWay),
            ("only-left.txt".to_owned(), compare::SyncAction::New),
        ]
    );
    assert_eq!(plan.copies(), 2);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(800.0, 600.0),
        app.dialog().expect("the preview"),
    );
    for text in [
        fl!("sync-folder-in-the-way"),
        fl!("sync-file-in-the-way"),
        fl!("sync-new"),
        fl!("sync-replace"),
    ] {
        assert!(ui.find(text.clone()).is_ok(), "{text:?} is not shown");
    }
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the preview")
            .matches_image(PathBuf::from(dir).join("sync-preview-kinds.png"))
            .expect("write the preview render");
    }
    drop(ui);

    // Confirmed, only the two copies are made, the link asking before it replaces
    // the file, and nothing fails
    let id = app.pending_operation_id;
    let _queued: Vec<_> = click_dialog(&app, &fl!("copy"))
        .into_iter()
        .map(|message| app.update(message))
        .collect();
    let Some((Operation::Copy { paths, .. }, _)) = app.pending_operations.get(&id) else {
        panic!("no copy: {:?}", app.pending_operations.keys());
    };
    assert_eq!(paths, &[a.join("current"), a.join("only-left.txt")]);
    assert_eq!(app.pending_operations.len(), 1);
    let asked = perform_answering(&mut app, id, |_| ReplaceResult::Replace(false));
    assert_eq!(asked, ["current"]);
    assert!(b.join("current").is_symlink());
    assert_eq!(fs::read_to_string(b.join("only-left.txt")).unwrap(), "left");
    assert!(b.join("file-here").is_dir());
    assert_eq!(fs::read_to_string(b.join("folder-here")).unwrap(), "file");
    assert_eq!(tree(&a), left_before);
    assert_eq!(tree(&b).len(), right_before.len() + 1);

    // Only such entries: Copy is disabled and nothing can start
    select(&mut app, left, &["file-here", "folder-here"]);
    let plan = preview(&mut app);
    assert_eq!(plan.copies(), 0);
    assert!(click_dialog(&app, &fl!("copy")).is_empty());
    assert!(app.pending_operations.is_empty());
    let messages = click_dialog(&app, &fl!("cancel"));
    for message in messages {
        let _ = app.update(message);
    }
    assert!(app.dialog_pages.front().is_none());

    // The other way round, the kinds are the opposite
    let _ = app.update(Message::SplitFocus(right));
    select(&mut app, right, &["file-here", "folder-here"]);
    let plan = preview(&mut app);
    assert_eq!(
        entries(&plan),
        [
            ("file-here".to_owned(), compare::SyncAction::FileInTheWay),
            (
                "folder-here".to_owned(),
                compare::SyncAction::FolderInTheWay
            ),
        ]
    );
    assert!(click_dialog(&app, &fl!("copy")).is_empty());
    assert_eq!(tree(&b).len(), right_before.len() + 1);
    assert_eq!(tree(&a), left_before);
}

/// Every pairing of a source and a destination entry of the kinds a name can
/// have, planned and then copied for real: the plan must say that an entry
/// is copied exactly when the copy succeeds, also where the destination pane
/// does not list the entry (a search result, below the pane's folder).
#[test]
fn sync_plan_agrees_with_the_copy_for_every_pairing_of_kinds() {
    use crate::config::IconSizes;
    use std::os::unix::fs::symlink;

    const SOURCES: [&str; 4] = ["file", "dir", "link-to-dir", "link-to-file"];
    const TARGETS: [&str; 6] = [
        "nothing",
        "file",
        "dir",
        "link-to-dir",
        "link-to-file",
        "broken-link",
    ];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    // Links of the two sides lead to other entries, or the copy would see one file
    for side in ["from", "to"] {
        fs::create_dir_all(outside.join(side).join("dir")).unwrap();
        fs::write(outside.join(side).join("dir/child"), "child").unwrap();
        // Files of the two sides differ in size, so none is alike
        fs::write(outside.join(side).join("file"), side).unwrap();
    }
    let make = |path: &Path, side: &str, kind: &str| {
        let link = |to: &str| symlink(outside.join(side).join(to), path).unwrap();
        match kind {
            "nothing" => {}
            "file" => fs::write(path, side).unwrap(),
            "dir" => {
                fs::create_dir(path).unwrap();
                fs::write(path.join("child"), "child").unwrap();
            }
            "link-to-dir" => link("dir"),
            "link-to-file" => link("file"),
            _ => link("missing"),
        }
    };

    for nested in [true, false] {
        let root = tmp.path().join(if nested { "nested" } else { "listed" });
        let (a, b) = (root.join("a"), root.join("b"));
        // Nested, the name is below a folder of the pane and the other pane
        // lists only that folder; listed, both panes show the entries
        let relative = |source: &str, target: &str| {
            if nested {
                PathBuf::from(source).join(target)
            } else {
                PathBuf::from(format!("{source}-{target}"))
            }
        };
        let pairs: Vec<_> = SOURCES
            .iter()
            .flat_map(|source| TARGETS.iter().map(move |target| (*source, *target)))
            .collect();
        for dir in [&a, &b] {
            fs::create_dir_all(dir).unwrap();
            for source in SOURCES.iter().filter(|_| nested) {
                fs::create_dir_all(dir.join(source)).unwrap();
            }
        }
        for (source, target) in &pairs {
            make(&a.join(relative(source, target)), "from", source);
            make(&b.join(relative(source, target)), "to", target);
        }

        let scan = |path: PathBuf| Location::Path(path).scan(IconSizes::default()).1;
        let from: Vec<_> = if nested {
            SOURCES.iter().flat_map(|k| scan(a.join(k))).collect()
        } else {
            scan(a.clone())
        };
        let search = Location::Search(
            SearchLocation::Path(a.clone()),
            "".into(),
            false,
            Instant::now(),
        );
        let from_location = if nested {
            search
        } else {
            Location::Path(a.clone())
        };
        let to_location = Location::Path(b.clone());
        let plan = compare::sync_plan(
            (&from_location, &from),
            (&to_location, &scan(b.clone())),
            &Default::default(),
            |_| true,
            |_, _| false,
        )
        .unwrap();

        let mut absent = Vec::new();
        for (source, target) in pairs {
            let name = relative(source, target);
            let Some(entry) = plan.entries.iter().find(|entry| entry.relative == name) else {
                absent.push((source, target));
                continue;
            };
            let to = b.join(&name).parent().unwrap().to_path_buf();
            let (_, done) = perform_operation(
                Operation::Copy {
                    paths: vec![a.join(&name)],
                    to,
                    verify: false,
                },
                Controller::default(),
                |_| ReplaceResult::Replace(false),
            );
            assert_eq!(
                entry.action.copies(),
                done.is_ok(),
                "{source} onto {target} (nested: {nested}): planned {:?}, copy {:?}",
                entry.action,
                done.as_ref().err().map(|err| err.to_string()),
            );
        }
        // Only the pairings that the listing shows as two folders are not rows: as
        // before, they have nothing to copy
        let folder = |kind| matches!(kind, "dir" | "link-to-dir");
        let expected: Vec<_> = if nested {
            Vec::new()
        } else {
            SOURCES
                .iter()
                .flat_map(|source| TARGETS.iter().map(move |target| (*source, *target)))
                .filter(|(source, target)| folder(*source) && folder(*target))
                .collect()
        };
        assert_eq!(absent, expected, "nested: {nested}");
    }
}

#[test]
fn details_counts_follow_operations_and_external_notifications() {
    use crate::item::{DirProgress, DirSize};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let (tmp, a, b) = folders();
    let mut app = app_in(tmp.path());
    let entity = app.tab_model.active();
    scan(&mut app, entity);

    let (tx, rx) = std::sync::mpsc::channel();
    let watcher = new_debouncer(
        Duration::from_millis(50),
        None,
        move |events: notify_debouncer_full::DebounceEventResult| {
            tx.send(events).ok();
        },
    )
    .unwrap();
    let _ = app.update(Message::NotifyWatcher(WatcherWrapper {
        watcher_opt: Some(watcher),
    }));

    let count = |app: &mut App, path: &Path| {
        let _ = app.update(Message::TabMessage(
            Some(entity),
            tab::Message::CalculateDirSizes(vec![path.to_path_buf()]),
        ));
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        let item = tab
            .items_opt()
            .unwrap()
            .iter()
            .find(|item| item.path_opt().is_some_and(|p| p == path))
            .unwrap();
        let Some(DirSize::Calculating(id, _)) = tab.dir_size(item) else {
            panic!("a walk should be started");
        };
        let id = *id;
        let total = runtime
            .block_on(crate::dir_size::calculate_dir_size(
                path,
                Controller::default(),
                Duration::ZERO,
                |_| true,
            ))
            .unwrap();
        let _ = app.update(Message::TabMessage(
            Some(entity),
            tab::Message::DirectorySize(
                id,
                DirSize::Directory {
                    counted: total.progress,
                    partial: total.incomplete,
                },
            ),
        ));
    };
    let size = |app: &App, path: &Path| {
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        let item = tab
            .items_opt()
            .unwrap()
            .iter()
            .find(|item| item.path_opt().is_some_and(|p| p == path))
            .unwrap();
        tab.dir_size(item).cloned()
    };

    count(&mut app, &a);
    count(&mut app, &b);
    let original = size(&app, &a);
    let previous = size(&app, &b);

    // Same-folder paste chooses a numbered destination, not the source.
    let duplicate = crate::operation::copy_unique_path(&a, tmp.path());
    let id = app.pending_operation_id;
    let _duplicate_task = app.operation(Operation::Copy {
        paths: vec![a.clone()],
        to: tmp.path().to_path_buf(),
        verify: false,
    });
    perform_answering(&mut app, id, |_| ReplaceResult::Replace(false));
    assert!(duplicate.join("apple.txt").is_file());
    assert_eq!(size(&app, &a), original);
    assert_eq!(size(&app, &b), previous);

    // Linux provides a separate tmpfs for a real cross-device drag.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let destination = tempfile::tempdir_in("/dev/shm").unwrap();
        assert_ne!(
            fs::metadata(&a).unwrap().dev(),
            fs::metadata(destination.path()).unwrap().dev(),
            "the drag must cross devices"
        );
        let id = app.pending_operation_id;
        let _drag_task = app.operation(Operation::Move {
            paths: vec![a.clone()],
            to: destination.path().to_path_buf(),
            cross_device_copy: true,
            verify: false,
        });
        perform_answering(&mut app, id, |_| ReplaceResult::Replace(false));
        assert_eq!(
            fs::read(destination.path().join("a/apple.txt")).unwrap(),
            fs::read(a.join("apple.txt")).unwrap()
        );
        assert_eq!(size(&app, &a), original);
        assert_eq!(size(&app, &b), previous);
    }

    let copy = Operation::Copy {
        paths: vec![b.join("banana.txt")],
        to: a.clone(),
        verify: false,
    };
    let id = app.pending_operation_id;
    let _copy_task = app.operation(copy);
    perform_answering(&mut app, id, |_| ReplaceResult::Replace(false));
    assert!(a.join("banana.txt").is_file());
    assert_eq!(size(&app, &a), None);
    assert_eq!(size(&app, &b), previous);
    count(&mut app, &a);
    assert_eq!(
        size(&app, &a),
        Some(DirSize::Directory {
            counted: DirProgress {
                bytes: 30,
                files: 3
            },
            partial: false,
        })
    );

    let id = app.pending_operation_id;
    let _move_task = app.operation(Operation::Move {
        paths: vec![a.join("banana.txt")],
        to: tmp.path().to_path_buf(),
        cross_device_copy: false,
        verify: false,
    });
    perform_answering(&mut app, id, |_| ReplaceResult::Replace(false));
    assert!(!a.join("banana.txt").exists());
    assert_eq!(size(&app, &a), None);
    assert_eq!(size(&app, &b), previous);

    // A different program writes directly inside the counted folder. Deliver
    // the real notification from the watcher, including its actual path.
    let external = b.join("external.txt");
    fs::write(&external, b"external").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let events = rx
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap()
            .unwrap();
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| !event.kind.is_access())
            .collect();
        let external_noticed = events.iter().any(|event| event.paths.contains(&external));
        let _ = app.update(Message::NotifyEvents(events));
        if external_noticed {
            break;
        }
    }
    assert_eq!(size(&app, &b), None);
    count(&mut app, &b);
    assert_eq!(
        size(&app, &b),
        Some(DirSize::Directory {
            counted: DirProgress {
                bytes: 18,
                files: 2
            },
            partial: false,
        })
    );
}

#[test]
fn details_search_results_keep_the_selection_after_a_counted_folder_changes() {
    use crate::item::{DirProgress, DirSize};
    use cosmic::iced::advanced::subscription::into_recipes;
    use cosmic::iced::futures::StreamExt;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("album-a");
    fs::create_dir(&folder).unwrap();
    fs::create_dir(tmp.path().join("album-b")).unwrap();
    fs::write(folder.join("first"), [0; 1000]).unwrap();
    let mut app = app_in(tmp.path());
    let entity = app.tab_model.active();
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

    let task = app.search_set(entity, Some("album".into()), None);
    for message in run_task(&runtime, task) {
        let _ = app.update(message);
    }
    let subscriptions = app.tab_model.data::<Tab>(entity).unwrap().subscription();
    runtime.block_on(async {
        let streams = into_recipes(subscriptions)
            .into_iter()
            .map(|recipe| recipe.stream(futures::stream::empty().boxed()));
        let mut messages = futures::stream::select_all(streams);
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let message = messages.next().await.unwrap();
                let finished = matches!(message, tab::Message::SearchFinished(..));
                let _ = app.update(Message::TabMessage(Some(entity), message));
                if finished {
                    break;
                }
            }
        })
        .await
        .unwrap();
    });
    select(&mut app, entity, "album-a");
    let search = app.tab_model.data::<Tab>(entity).unwrap().location.clone();
    assert_eq!(
        app.tab_model
            .data::<Tab>(entity)
            .unwrap()
            .items_opt()
            .unwrap()
            .len(),
        2
    );

    let _ = app.update(Message::TabMessage(
        Some(entity),
        tab::Message::CalculateDirSizes(vec![folder.clone()]),
    ));
    let tab = app.tab_model.data::<Tab>(entity).unwrap();
    let item = tab
        .items_opt()
        .unwrap()
        .iter()
        .find(|item| item.path_opt() == Some(&folder))
        .unwrap();
    let Some(DirSize::Calculating(id, _)) = tab.dir_size(item) else {
        panic!("count should run")
    };
    let id = *id;
    let total = runtime
        .block_on(crate::dir_size::calculate_dir_size(
            &folder,
            Controller::default(),
            Duration::ZERO,
            |_| true,
        ))
        .unwrap();
    assert_eq!(
        total.progress,
        DirProgress {
            bytes: 1000,
            files: 1
        }
    );
    let _ = app.update(Message::TabMessage(
        Some(entity),
        tab::Message::DirectorySize(
            id,
            DirSize::Directory {
                counted: total.progress,
                partial: false,
            },
        ),
    ));

    let external = folder.join("external");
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
        let _ = app.update(Message::NotifyEvents(events));
        if noticed {
            break;
        }
    }
    let tab = app.tab_model.data::<Tab>(entity).unwrap();
    assert_eq!(tab.location, search);
    assert_eq!(tab.items_opt().unwrap().len(), 2);
    assert_eq!(selected_names(&app, entity), ["album-a"]);
    let item = tab
        .items_opt()
        .unwrap()
        .iter()
        .find(|item| item.path_opt() == Some(&folder))
        .unwrap();
    assert_eq!(tab.dir_size(item), None);
}

/// The same operation outcomes must invalidate only folders that received changes.
#[test]
fn details_counts_follow_copy_and_move_on_every_ending() {
    use crate::item::DirSize;
    use crate::operation::destination::{
        Stage,
        fault::{Disconnect, LostAck},
    };
    use crate::operation::reader::throttle::Throttle;
    use std::sync::atomic::Ordering;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();

    for scenario in ["paste", "duplicate", "move", "drag"] {
        for ending in ["success", "cancel", "failure"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let source = root.join("source");
            let target = root.join("target");
            let other = root.join("other");
            for folder in [&source, &target, &other] {
                fs::create_dir(folder).unwrap();
            }
            let first = source.join("first");
            let second = source.join("second");
            fs::write(&first, [0; 1024]).unwrap();
            fs::write(&second, [1; 1024]).unwrap();
            let cross = (scenario == "drag").then(|| tempfile::tempdir_in("/dev/shm").unwrap());
            let destination = match scenario {
                "duplicate" => root.to_owned(),
                "drag" => cross.as_ref().unwrap().path().to_owned(),
                _ => target.clone(),
            };
            if scenario == "move" && ending != "failure" {
                fs::write(target.join("second"), b"existing").unwrap();
            }
            let mut app = app_in(root);
            let entity = app.tab_model.active();
            scan(&mut app, entity);
            let destination_entity = if scenario == "drag" {
                let (entity, _task) = app.open_tab_entity(
                    Location::Path(destination.clone()),
                    false,
                    None,
                    widget::Id::unique(),
                );
                scan(&mut app, entity);
                entity
            } else {
                entity
            };
            let (other_entity, _task) = app.open_tab_entity(
                Location::Path(other.clone()),
                false,
                None,
                widget::Id::unique(),
            );
            scan(&mut app, other_entity);
            let item = |path: &Path| {
                crate::item::item_from_path(path.to_owned(), IconSizes::default()).unwrap()
            };
            let size = |app: &App, entity, path: &Path| {
                app.tab_model
                    .data::<Tab>(entity)
                    .unwrap()
                    .dir_size(&item(path))
                    .cloned()
            };
            for (tab, path) in [
                (entity, &source),
                (entity, &other),
                (other_entity, &other),
                (destination_entity, &destination),
            ] {
                let _ = app.update(Message::TabMessage(
                    Some(tab),
                    tab::Message::CalculateDirSizes(vec![path.clone()]),
                ));
                let Some(DirSize::Calculating(id, _)) = size(&app, tab, path) else {
                    panic!("missing count")
                };
                let total = runtime
                    .block_on(crate::dir_size::calculate_dir_size(
                        path,
                        Controller::default(),
                        Duration::ZERO,
                        |_| true,
                    ))
                    .unwrap();
                let _ = app.update(Message::TabMessage(
                    Some(tab),
                    tab::Message::DirectorySize(
                        id,
                        DirSize::Directory {
                            counted: total.progress,
                            partial: total.incomplete,
                        },
                    ),
                ));
            }
            let original = size(&app, entity, &source);
            let untouched = size(&app, entity, &other);
            let untouched_current = size(&app, other_entity, &other);
            let operation = match scenario {
                "paste" => Operation::Copy {
                    paths: vec![first.clone()],
                    to: destination.clone(),
                    verify: false,
                },
                "duplicate" => Operation::Copy {
                    paths: vec![source.clone()],
                    to: destination.clone(),
                    verify: false,
                },
                "move" => Operation::Move {
                    paths: vec![first.clone(), second.clone()],
                    to: destination.clone(),
                    cross_device_copy: false,
                    verify: false,
                },
                "drag" => Operation::Move {
                    paths: vec![source.clone()],
                    to: destination.clone(),
                    cross_device_copy: true,
                    verify: false,
                },
                _ => unreachable!(),
            };
            let fault = (ending == "failure" && scenario != "move").then(|| {
                Disconnect::at(
                    if scenario == "paste" {
                        Stage::Write
                    } else {
                        Stage::Save
                    },
                    &destination,
                )
            });
            let lost = (ending == "failure" && scenario == "move")
                .then(|| LostAck::at(Stage::Publish, &target.join("second")));
            let throttle =
                (ending == "cancel" && scenario != "move").then(|| Throttle::holding(&source, 0));
            let id = app.pending_operation_id;
            let _task = app.operation(operation);
            let (operation, controller) = app.pending_operations[&id].clone();
            let done = if let Some(throttle) = &throttle {
                let count = throttle.checkpoints();
                let worker = std::thread::spawn(move || {
                    perform_operation(operation, controller, |_| ReplaceResult::Replace(false)).1
                });
                let deadline = Instant::now() + Duration::from_secs(10);
                while count.load(Ordering::SeqCst) == 0 {
                    assert!(
                        !worker.is_finished() && Instant::now() < deadline,
                        "copy did not reach a write: {scenario}"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = app.update(Message::PendingCancel(id));
                worker.join().unwrap()
            } else {
                perform_operation(operation, controller, |_| {
                    if ending == "cancel" {
                        let _ = app.update(Message::PendingCancel(id));
                    }
                    ReplaceResult::Replace(false)
                })
                .1
            };
            if let Some(fault) = &fault {
                assert!(fault.happened(), "{scenario}");
            }
            drop(fault);
            drop(lost);
            match done {
                Ok(selection) => {
                    assert_eq!(ending, "success", "{scenario}");
                    let _ = app.update(Message::PendingComplete(id, selection));
                }
                Err(error) => {
                    assert_ne!(ending, "success", "{scenario}: {error}");
                    let _ = app.update(Message::PendingError(id, error));
                }
            }
            assert_eq!(
                size(&app, destination_entity, &destination),
                None,
                "{scenario} {ending}: destination"
            );
            assert_eq!(
                size(&app, entity, &source),
                if scenario == "move" { None } else { original },
                "{scenario} {ending}: source"
            );
            assert_eq!(
                size(&app, entity, &other),
                untouched,
                "{scenario} {ending}: unrelated folder"
            );
            // Deliver a real rescan in the other open folder, where nothing changed.
            let location = Location::Path(other.clone());
            let (parent, items) = location.scan(IconSizes::default());
            let _ = app.update(Message::TabRescan(
                other_entity,
                location,
                parent,
                items,
                None,
            ));
            assert_eq!(
                size(&app, other_entity, &other),
                untouched_current,
                "{scenario} {ending}: unrelated open folder"
            );
            scan(&mut app, entity);
            assert_eq!(
                size(&app, entity, &other),
                untouched,
                "{scenario} {ending}: rescan"
            );
            assert!(
                app.tab_model
                    .data::<Tab>(entity)
                    .unwrap()
                    .dir_size_subscriptions()
                    .next()
                    .is_none()
            );
            if scenario == "move" {
                assert!(!first.exists() && target.join("first").exists(), "{ending}");
            } else {
                assert!(first.exists(), "{scenario} {ending}");
            }
        }
    }
}
