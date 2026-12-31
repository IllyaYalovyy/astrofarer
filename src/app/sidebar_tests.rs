use super::*;
use crate::config::CONFIG_VERSION;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::iced::advanced::subscription::{Hasher as SubscriptionHasher, into_recipes};
use cosmic::iced::clipboard::dnd::{DndEvent, DndSurface, OfferEvent};
use cosmic::iced::core::clipboard;
use cosmic::iced::core::keyboard::{Location as KeyLocation, key};
use cosmic::iced::core::mouse;
use cosmic::iced::core::renderer::Headless;
use cosmic::iced::futures::{FutureExt, StreamExt};
use cosmic::iced::runtime::window::raw_window_handle::{
    HandleError, HasWindowHandle, WindowHandle,
};
use cosmic::iced::{Point, Rectangle, keyboard};
use iced_test::Simulator;
use iced_test::runtime::{UserInterface, user_interface};
use std::hash::Hasher;
use tempfile::TempDir;

type Msg = cosmic::Action<Message>;
type Ui<'a> = Simulator<'a, Msg, cosmic::Theme, cosmic::Renderer>;

const FRAME: Size = Size::new(280.0, 640.0);

/// Settings and folders in a temporary directory. The favorites are `alpha`, `bravo`,
/// `gone` (which does not exist) and `delta`, labelled `Delta share`.
struct Fixture {
    dir: TempDir,
    runtime: tokio::runtime::Runtime,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["alpha", "bravo", "delta", "echo"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let fixture = Self { dir, runtime };
        let favorites = vec![
            Favorite::Path(fixture.path("alpha")),
            Favorite::Path(fixture.path("bravo")),
            Favorite::Path(fixture.path("gone")),
            Favorite::Named {
                path: fixture.path("delta"),
                name: "Delta share".into(),
            },
        ];
        fixture
            .saved()
            .set_favorites(&fixture.handler(), favorites)
            .unwrap();
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn handler(&self) -> cosmic_config::Config {
        cosmic_config::Config::with_custom_path(
            "sidebar-test",
            CONFIG_VERSION,
            self.dir.path().join("config"),
        )
        .unwrap()
    }

    /// The settings as a newly started window reads them.
    fn saved(&self) -> Config {
        Config::get_entry(&self.handler()).unwrap_or_else(|(_, config)| config)
    }

    fn saved_names(&self) -> Vec<String> {
        names(&self.saved().favorites)
    }

    /// Starts a window showing the folder `open`.
    fn start(&self, open: &str) -> App {
        let _runtime = self.runtime.enter();
        let mut app = App::init(
            Core::default(),
            Flags {
                config_handler: Some(self.handler()),
                config: self.saved(),
                state_handler: None,
                state: State::default(),
                locations: vec![Location::Path(self.path(open))],
                uris: Vec::new(),
            },
        )
        .0;
        // The running app highlights the open folder once its first tab has loaded
        let _ = app.update_nav_model();
        app
    }
}

const START: [&str; 4] = ["alpha", "bravo", "gone", "Delta share"];

fn names(favorites: &[Favorite]) -> Vec<String> {
    favorites
        .iter()
        .map(|f| f.display_name().unwrap_or_default())
        .collect()
}

fn row_names(app: &App) -> Vec<String> {
    app.nav_favorites()
        .into_iter()
        .map(|(entity, _)| app.nav_model.text(entity).unwrap().to_string())
        .collect()
}

fn entity(app: &App, name: &str) -> Entity {
    app.nav_model
        .iter()
        .find(|&e| app.nav_model.text(e) == Some(name))
        .unwrap_or_else(|| panic!("no sidebar item {name}"))
}

fn sidebar(app: &App) -> Ui<'_> {
    Simulator::with_size(
        iced_test::core::Settings::default(),
        FRAME,
        app.nav_bar().expect("the sidebar is shown"),
    )
}

fn headless_renderer() -> cosmic::Renderer {
    iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
        cosmic::iced::Font::DEFAULT,
        cosmic::iced::Pixels(16.0),
        std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
    ))
    .expect("headless renderer")
}

/// The places of the sidebar where the compositor delivers a drop.
fn destinations(app: &App) -> Vec<Rectangle> {
    let mut renderer = headless_renderer();
    let ui = UserInterface::build(
        app.nav_bar().expect("the sidebar is shown"),
        FRAME,
        user_interface::Cache::default(),
        &mut renderer,
    );
    // The sidebar's scrollable and this call each reverse the list, leaving item order
    ui.dnd_rectangles(0, &renderer)
        .into_rectangles()
        .iter()
        .map(|destination| {
            let r = &destination.rectangle;
            Rectangle {
                x: r.x as f32,
                y: r.y as f32,
                width: r.width as f32,
                height: r.height as f32,
            }
        })
        .collect()
}

/// Bounds of the sidebar item `text`. The sidebar draws its labels itself, so they are
/// found by the drop rectangle it registers for every item.
fn bounds(app: &App, text: &str) -> Rectangle {
    let mut rectangles = destinations(app);
    // All but the one covering the favorites are the rows
    rectangles.retain(|r| r.height < 40.0);
    assert_eq!(rectangles.len(), app.nav_model.len());
    rectangles[usize::from(app.nav_model.position(entity(app, text)).unwrap())]
}

fn mouse_event(event: mouse::Event) -> Event {
    Event::Mouse(event)
}

fn move_to(ui: &mut Ui<'_>, position: Point) {
    ui.point_at(position);
    ui.simulate([mouse_event(mouse::Event::CursorMoved { position })]);
}

fn button(ui: &mut Ui<'_>, pressed: bool, button: mouse::Button) {
    ui.simulate([mouse_event(if pressed {
        mouse::Event::ButtonPressed(button)
    } else {
        mouse::Event::ButtonReleased(button)
    })]);
}

fn drag(ui: &mut Ui<'_>, from: Point, to: Point) {
    move_to(ui, from);
    button(ui, true, mouse::Button::Left);
    move_to(ui, Point::new(from.x, from.y + 12.0));
    move_to(ui, to);
    button(ui, false, mouse::Button::Left);
}

fn click(ui: &mut Ui<'_>, at: Point) {
    move_to(ui, at);
    button(ui, true, mouse::Button::Left);
    button(ui, false, mouse::Button::Left);
}

fn app_messages(ui: Ui<'_>) -> Vec<Message> {
    ui.into_messages()
        .filter_map(|message| match message {
            cosmic::Action::App(message) => Some(message),
            _ => None,
        })
        .collect()
}

fn deliver(app: &mut App, messages: Vec<Message>) {
    for message in messages {
        let _ = app.update(message);
    }
}

/// Top and bottom half of a row, found from the bounds of its label.
fn above(row: Rectangle) -> Point {
    Point::new(row.center_x(), row.center_y() - 4.0)
}

fn below(row: Rectangle) -> Point {
    Point::new(row.center_x(), row.center_y() + 4.0)
}

#[test]
fn dragging_a_favorite_saves_the_order_which_survives_a_restart() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let alpha = entity(&app, "alpha");
    assert_eq!(app.nav_model.active(), alpha);

    let from = bounds(&app, "alpha").center();
    let to = below(bounds(&app, "gone"));
    let mut ui = sidebar(&app);
    drag(&mut ui, from, to);
    let messages = app_messages(ui);
    // The release must not also open the dragged favorite
    assert!(
        matches!(
            messages.as_slice(),
            [Message::NavFavoriteMove(e, FavoriteMove::ToRow(3))] if *e == alpha
        ),
        "{messages:?}"
    );
    deliver(&mut app, messages);

    let expected = ["bravo", "gone", "alpha", "Delta share"];
    assert_eq!(fixture.saved_names(), expected);
    assert_eq!(names(&app.config.favorites), expected);
    assert_eq!(row_names(&app), expected);
    // The selection moved with the favorite and the tab did not change
    assert_eq!(app.nav_model.active(), alpha);
    let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
    assert_eq!(tab.location, Location::Path(fixture.path("alpha")));

    // The moved items are what a rebuilt sidebar shows
    let _ = app.update_nav_model();
    assert_eq!(row_names(&app), expected);
    assert_eq!(row_names(&fixture.start("alpha")), expected);
}

#[test]
fn a_click_still_opens_a_favorite() {
    let fixture = Fixture::new();
    let app = fixture.start("alpha");
    let bravo = entity(&app, "bravo");
    let at = bounds(&app, "bravo").center();
    let mut ui = sidebar(&app);
    click(&mut ui, at);
    let messages: Vec<Msg> = ui.into_messages().collect();
    assert!(
        messages.iter().any(|m| matches!(
            m,
            cosmic::Action::Cosmic(cosmic::app::Action::NavBar(e)) if *e == bravo
        )),
        "{messages:?}"
    );
}

#[test]
fn other_entries_cannot_be_dragged_and_favorites_stay_in_their_section() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let trash = fl!("trash");
    let recents = fl!("recents");

    let [alpha, bravo, delta, trash_row, recents_row] =
        ["alpha", "bravo", "Delta share", &trash, &recents].map(|t| bounds(&app, t));
    let mut ui = sidebar(&app);
    // Recents and Trash cannot be dragged among the favorites
    drag(&mut ui, trash_row.center(), above(bravo));
    drag(&mut ui, recents_row.center(), below(bravo));
    // A favorite cannot be dropped on them, below them or beside the sidebar
    drag(&mut ui, alpha.center(), recents_row.center());
    drag(&mut ui, bravo.center(), trash_row.center());
    drag(
        &mut ui,
        bravo.center(),
        Point::new(20.0, FRAME.height - 5.0),
    );
    drag(
        &mut ui,
        delta.center(),
        Point::new(FRAME.width + 50.0, alpha.y),
    );
    // Escape cancels
    move_to(&mut ui, delta.center());
    button(&mut ui, true, mouse::Button::Left);
    move_to(&mut ui, above(alpha));
    let _ = ui.simulate(iced_test::simulator::tap_key(
        keyboard::key::Named::Escape,
        None,
    ));
    button(&mut ui, false, mouse::Button::Left);
    let messages = app_messages(ui);
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, Message::NavFavoriteMove(..))),
        "{messages:?}"
    );

    // Nor can the app be asked to move them
    let first_entity = app.nav_model.iter().next().unwrap();
    for other in [first_entity, entity(&app, &trash)] {
        for change in [FavoriteMove::Up, FavoriteMove::Down, FavoriteMove::ToRow(0)] {
            let _ = app.update(Message::NavFavoriteMove(other, change));
        }
    }
    let beyond = entity(&app, "alpha");
    let _ = app.update(Message::NavFavoriteMove(beyond, FavoriteMove::ToRow(5)));
    assert_eq!(fixture.saved_names(), START);
    assert_eq!(row_names(&app), START);
}

#[test]
fn a_drag_is_dropped_if_the_favorites_change_under_it() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let mut cache = user_interface::Cache::default();
    let mut renderer = headless_renderer();
    let mut messages = Vec::new();

    let from = bounds(&app, "alpha").center();
    let to = below(bounds(&app, "gone"));
    let mut run = |app: &App, cache: user_interface::Cache, events: &[Event], at: Point| {
        let mut ui = UserInterface::build(app.nav_bar().unwrap(), FRAME, cache, &mut renderer);
        let _ = ui.update(
            events,
            mouse::Cursor::Available(at),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        ui.into_cache()
    };
    let moved = |position| mouse_event(mouse::Event::CursorMoved { position });
    cache = run(
        &app,
        cache,
        &[mouse_event(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        ))],
        from,
    );
    cache = run(&app, cache, &[moved(to)], to);

    // Another window removes a favorite during the drag
    let mut config = fixture.saved();
    let mut favorites = config.favorites.clone();
    favorites.remove(1);
    config.set_favorites(&fixture.handler(), favorites).unwrap();
    let _ = app.update(Message::Config(fixture.saved()));

    let _ = run(
        &app,
        cache,
        &[mouse_event(mouse::Event::ButtonReleased(
            mouse::Button::Left,
        ))],
        to,
    );
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, cosmic::Action::App(Message::NavFavoriteMove(..)))),
        "{messages:?}"
    );
}

#[test]
fn menu_moves_stop_at_the_ends() {
    let fixture = Fixture::new();
    let mut app = fixture.start("bravo");
    let alpha = entity(&app, "alpha");
    let delta = entity(&app, "Delta share");

    let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveUp(alpha)));
    let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveDown(delta)));
    assert_eq!(fixture.saved_names(), START);

    // The favorite whose folder is gone moves like any other, and keeps its place in
    // the settings when others move past it
    let gone = entity(&app, "gone");
    let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveUp(gone)));
    assert_eq!(
        fixture.saved_names(),
        ["alpha", "gone", "bravo", "Delta share"]
    );
    let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveDown(alpha)));
    assert_eq!(
        fixture.saved_names(),
        ["gone", "alpha", "bravo", "Delta share"]
    );
    assert_eq!(app.nav_model.active(), entity(&app, "bravo"));
}

fn ctrl_shift(named: key::Named) -> Event {
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: Key::Named(named),
        modified_key: Key::Named(named),
        physical_key: key::Physical::Code(key::Code::ArrowDown),
        location: KeyLocation::Standard,
        modifiers: Modifiers::CTRL | Modifiers::SHIFT,
        text: None,
        repeat: false,
    })
}

fn keyboard_moves(messages: &[Message]) -> Vec<(Entity, FavoriteMove)> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::NavFavoriteMove(e, change) => Some((*e, *change)),
            _ => None,
        })
        .collect()
}

#[test]
fn keys_move_the_focused_favorite_and_the_focus_follows_it() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let alpha = entity(&app, "alpha");
    let trash = fl!("trash");
    let mut renderer = headless_renderer();
    let mut cache = user_interface::Cache::default();
    let alpha_at = bounds(&app, "alpha").center();
    let trash_at = bounds(&app, &trash).center();

    // One interface kept across rebuilds, as in the running app
    let mut run = |app: &mut App, events: &[Event], at: Point| {
        let mut messages = Vec::new();
        let mut ui = UserInterface::build(
            app.nav_bar().unwrap(),
            FRAME,
            std::mem::take(&mut cache),
            &mut renderer,
        );
        let (_, statuses) = ui.update(
            events,
            mouse::Cursor::Available(at),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        cache = ui.into_cache();
        let messages: Vec<Message> = messages
            .into_iter()
            .filter_map(|m| match m {
                cosmic::Action::App(m) => Some(m),
                _ => None,
            })
            .collect();
        let moves = keyboard_moves(&messages);
        deliver(app, messages);
        (moves, statuses)
    };
    let click = [
        mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
        mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
    ];
    let down = [ctrl_shift(key::Named::ArrowDown)];
    let up = [ctrl_shift(key::Named::ArrowUp)];

    // Nothing has the focus
    let (moves, statuses) = run(&mut app, &down, Point::ORIGIN);
    assert!(moves.is_empty());
    assert_eq!(statuses, [cosmic::iced::event::Status::Ignored]);

    run(&mut app, &click, alpha_at);
    for _ in 0..2 {
        let (moves, statuses) = run(&mut app, &down, Point::ORIGIN);
        assert_eq!(moves, [(alpha, FavoriteMove::Down)]);
        assert_eq!(statuses, [cosmic::iced::event::Status::Captured]);
    }
    assert_eq!(
        fixture.saved_names(),
        ["bravo", "gone", "alpha", "Delta share"]
    );
    // Our own write coming back from the watcher keeps the focus
    let _ = app.update(Message::Config(fixture.saved()));
    let (moves, _) = run(&mut app, &up, Point::ORIGIN);
    assert_eq!(moves, [(alpha, FavoriteMove::Up)]);
    assert_eq!(
        fixture.saved_names(),
        ["bravo", "alpha", "gone", "Delta share"]
    );

    // Other entries are left alone
    run(&mut app, &click, trash_at);
    let (moves, _) = run(&mut app, &up, Point::ORIGIN);
    assert!(moves.is_empty());
}

fn right_click(ui: &mut Ui<'_>, at: Point) {
    move_to(ui, at);
    button(ui, true, mouse::Button::Right);
    button(ui, false, mouse::Button::Right);
}

/// Opens the context menu of `row` once for every height below the pointer and clicks
/// there. Returns what each enabled entry sends, with the height it was first hit at.
/// The menu is an overlay without text a test could select.
fn menu_entries(app: &App, row: &str) -> Vec<(f32, NavMenuAction)> {
    let at = bounds(app, row).center();
    let mut entries: Vec<(f32, NavMenuAction)> = Vec::new();
    for offset in (6..320u16).step_by(12).map(f32::from) {
        let mut ui = wide_sidebar(app);
        right_click(&mut ui, at);
        // The menu starts at the pointer, which has to move in it before it reacts
        move_to(&mut ui, Point::new(at.x + 40.0, at.y + 6.0));
        click(&mut ui, Point::new(at.x + 40.0, at.y + offset));
        for message in app_messages(ui) {
            if let Message::NavMenuAction(action) = message
                && !entries.iter().any(|&(_, a)| a == action)
            {
                entries.push((offset, action));
            }
        }
    }
    entries
}

/// The sidebar in a frame with room for its context menu.
fn wide_sidebar(app: &App) -> Ui<'_> {
    Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(600.0, FRAME.height),
        app.nav_bar().expect("the sidebar is shown"),
    )
}

/// Draws the interface to `name` in `dir`; false if it differs from an image already there.
fn render(ui: &mut Ui<'_>, dir: &Path, name: &str) -> bool {
    ui.snapshot(&cosmic::Theme::dark())
        .expect("render the sidebar")
        .matches_image(dir.join(format!("{name}.png")))
        .expect("write the render")
}

#[test]
fn trash_sidebar_uses_deferred_state() {
    #[cfg(feature = "gvfs")]
    crate::trash::FORBID_TRASH_COUNT_QUERY.set(true);

    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let trash = fl!("trash");
    let artifacts = std::env::var_os("KTASK_ARTIFACT_DIR").map(PathBuf::from);
    let render_trash_menu = |app: &App, name: &str| {
        if let Some(dir) = &artifacts {
            let mut ui = wide_sidebar(app);
            right_click(&mut ui, bounds(app, &trash).center());
            render(&mut ui, dir, name);
        }
    };
    let assert_sidebar = |app: &App, icon_name, offers_empty_trash| {
        let entity = entity(app, &trash);
        assert_eq!(app.trash_icon_name(), icon_name);
        let svg_id = |icon: icon::Icon| icon.into_svg_handle().map(|handle| handle.id());
        assert_eq!(
            svg_id(app.nav_model.icon(entity).expect("Trash row icon").clone()),
            svg_id(icon::from_name(icon_name).size(16).icon())
        );
        let entries = menu_entries(app, &trash);
        assert!(
            entries
                .iter()
                .any(|&(_, action)| action == NavMenuAction::OpenInNewTab(entity))
        );
        assert_eq!(
            entries
                .iter()
                .any(|&(_, action)| action == NavMenuAction::EmptyTrash),
            offers_empty_trash
        );
    };

    let startup_request = app.trash_state_request;
    assert_eq!(startup_request, 1);
    assert_sidebar(&app, "user-trash-symbolic", false);

    // Monitor registration can start a refresh before the startup result arrives.
    let monitor_refresh = app.update(Message::RescanTrash);
    let monitor_request = app.trash_state_request;
    assert_eq!(monitor_refresh.units(), 1);
    drop(monitor_refresh);
    let _ = app.update(Message::TrashStateLoaded {
        request: startup_request,
        result: Ok(false),
    });
    assert_sidebar(&app, "user-trash-full-symbolic", true);
    let _ = app.update(Message::TrashStateLoaded {
        request: monitor_request,
        result: Err("count temporarily unavailable".into()),
    });
    let _ = app.update_nav_model();
    assert_sidebar(&app, "user-trash-full-symbolic", true);
    render_trash_menu(&app, "sidebar-trash-full-menu");

    // Discard a refresh and retry. A late result from the earlier request
    // must not overwrite the state delivered by the retry.
    let refresh = app.update(Message::RescanTrash);
    let earlier_request = app.trash_state_request;
    assert_eq!(refresh.units(), 1);
    drop(refresh);

    let key = MounterKey("gvfs");
    let (changes, pending) = watch::channel(());
    let recipe = into_recipes(App::trash_subscription(key, pending))
        .pop()
        .unwrap();
    let mut hasher = SubscriptionHasher::default();
    recipe.hash(&mut hasher);
    let trash_subscription_id = hasher.finish();
    let has_trash_subscription = |app: &App| {
        into_recipes(app.subscription()).into_iter().any(|recipe| {
            let mut hasher = SubscriptionHasher::default();
            recipe.hash(&mut hasher);
            hasher.finish() == trash_subscription_id
        })
    };
    let mut trash_events = recipe.stream(futures::stream::empty().boxed());

    let _ = app.copy_to(&[fixture.path("alpha")]);
    assert!(app.file_dialog_opt.is_some());
    assert_eq!(has_trash_subscription(&app), MOUNTERS.contains_key(&key));
    changes.send_replace(());
    let _ = app.update(Message::CopyToResult(DialogResult::Cancel));
    assert!(app.file_dialog_opt.is_none());
    assert_eq!(has_trash_subscription(&app), MOUNTERS.contains_key(&key));

    let notification = trash_events
        .next()
        .now_or_never()
        .flatten()
        .expect("queued Trash change");
    let retry = app.update(notification);
    let retry_request = app.trash_state_request;
    assert_eq!(retry.units(), 1);
    assert!(retry_request > earlier_request);
    drop(retry);
    let _ = app.update(Message::TrashStateLoaded {
        request: retry_request,
        result: Ok(true),
    });
    let _ = app.update(Message::TrashStateLoaded {
        request: earlier_request,
        result: Ok(false),
    });
    assert_sidebar(&app, "user-trash-symbolic", false);
    render_trash_menu(&app, "sidebar-trash-empty-menu");

    #[cfg(feature = "gvfs")]
    crate::trash::FORBID_TRASH_COUNT_QUERY.set(false);
}

#[test]
fn context_menu_offers_moves_which_are_disabled_at_the_ends() {
    let fixture = Fixture::new();
    let app = fixture.start("alpha");
    let mut places = Vec::new();
    for (row, up_enabled, down_enabled) in [
        ("alpha", false, true),
        ("bravo", true, true),
        ("Delta share", true, false),
    ] {
        let item = entity(&app, row);
        let entries = menu_entries(&app, row);
        let place = |wanted| entries.iter().find(|(_, a)| *a == wanted).map(|&(y, _)| y);
        let up = place(NavMenuAction::MoveUp(item));
        let down = place(NavMenuAction::MoveDown(item));
        assert_eq!(up.is_some(), up_enabled, "{row}: {entries:?}");
        assert_eq!(down.is_some(), down_enabled, "{row}: {entries:?}");
        let label = place(NavMenuAction::ChangeSidebarLabel(item)).expect("rename entry");
        places.push((up.map(|y| label - y), down.map(|y| label - y)));
    }
    // A disabled entry keeps its place in the menu
    let (up, down) = places[1];
    assert!(up > down, "{places:?}");
    assert_eq!(places[0], (None, down));
    assert_eq!(places[2], (up, None));

    // Entries which are not favorites offer no moves
    let entries = menu_entries(&app, &fl!("trash"));
    assert!(!entries.is_empty());
    assert!(
        !entries
            .iter()
            .any(|(_, a)| matches!(a, NavMenuAction::MoveUp(_) | NavMenuAction::MoveDown(_))),
        "{entries:?}"
    );
}

#[test]
fn a_favorite_opens_in_the_pane_beside_the_focused_one() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    let left = app.tab_model.active();
    let folder =
        |app: &App, pane: Entity| app.tab_model.data::<Tab>(pane).unwrap().location.clone();
    let choose = |app: &mut App, row: &str| {
        let action = NavMenuAction::OpenInSplitView(entity(app, row));
        let entries = menu_entries(app, row);
        assert!(
            entries.iter().any(|&(_, a)| a == action),
            "{row}: {entries:?}"
        );
        let _ = app.update_and_answer(Message::NavMenuAction(action));
    };

    choose(&mut app, "bravo");
    let right = app.split_panes().expect("the window is split").other();
    assert_eq!(folder(&app, right), Location::Path(fixture.path("bravo")));
    assert!(app.tab_model.is_active(left), "the focus stays");

    // Already split, the other pane goes there
    choose(&mut app, &fl!("trash"));
    assert_eq!(app.split_panes().unwrap().panes, [left, right]);
    assert_eq!(folder(&app, right), Location::Trash);
    assert_eq!(folder(&app, left), Location::Path(fixture.path("alpha")));
}

/// Renders the sidebar before, during and after a move, and the context menus. Saved to
/// `KTASK_ARTIFACT_DIR` when it is set; use `ICED_TEST_BACKEND=tiny-skia`.
#[test]
fn rendered_sidebar_shows_the_move_and_the_menu() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::env::var_os("KTASK_ARTIFACT_DIR")
        .map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);

    let from = bounds(&app, "alpha").center();
    let to = below(bounds(&app, "gone"));
    let messages = {
        let mut ui = wide_sidebar(&app);
        render(&mut ui, &dir, "sidebar-1-before");
        move_to(&mut ui, from);
        button(&mut ui, true, mouse::Button::Left);
        move_to(&mut ui, to);
        render(&mut ui, &dir, "sidebar-2-dragging");
        button(&mut ui, false, mouse::Button::Left);
        app_messages(ui)
    };
    deliver(&mut app, messages);
    assert_eq!(row_names(&app), ["bravo", "gone", "alpha", "Delta share"]);

    let mut ui = wide_sidebar(&app);
    render(&mut ui, &dir, "sidebar-3-after");
    for (row, name) in [
        ("bravo", "sidebar-4-menu-first"),
        ("gone", "sidebar-5-menu-middle"),
        ("Delta share", "sidebar-6-menu-last"),
    ] {
        let at = bounds(&app, row).center();
        let mut ui = wide_sidebar(&app);
        right_click(&mut ui, at);
        render(&mut ui, &dir, name);
    }
}

#[test]
fn the_insertion_indicator_is_drawn_while_dragging() {
    let fixture = Fixture::new();
    let app = fixture.start("alpha");
    let tmp = tempfile::tempdir().unwrap();
    let from = bounds(&app, "alpha").center();
    let to = below(bounds(&app, "bravo"));
    let mut ui = sidebar(&app);
    // A drop outside the favorites has no indicator, one between them does
    let outside = Point::new(from.x, FRAME.height - 5.0);
    move_to(&mut ui, from);
    button(&mut ui, true, mouse::Button::Left);
    move_to(&mut ui, outside);
    assert!(render(&mut ui, tmp.path(), "no-indicator"));
    move_to(&mut ui, to);
    assert!(!render(&mut ui, tmp.path(), "no-indicator"));
    move_to(&mut ui, outside);
    assert!(render(&mut ui, tmp.path(), "no-indicator"));
}

struct NoSurface;

impl HasWindowHandle for NoSurface {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

/// Drags `paths` from another widget over the sidebar through `route` and drops them at
/// its end, with the events the compositor sends, and returns what the sidebar reports.
fn drop_files(app: &App, paths: &[PathBuf], route: &[Point], action: DndAction) -> Vec<Message> {
    let data: String = paths
        .iter()
        .map(|path| format!("{}\r\n", url::Url::from_file_path(path).unwrap()))
        .collect();
    let destinations = destinations(app);
    for at in route {
        assert!(
            destinations.iter().any(|r| r.contains(*at)),
            "no drop is delivered at {at:?}"
        );
    }
    let coordinates = |at: Point| (f64::from(at.x), f64::from(at.y));
    let mime = "text/uri-list".to_string();
    let (x, y) = coordinates(route[0]);
    let mut offers = vec![
        OfferEvent::Enter {
            x,
            y,
            mime_types: vec![mime.clone()],
            surface: DndSurface(Arc::new(NoSurface)),
        },
        OfferEvent::SelectedAction(action),
    ];
    offers.extend(route.iter().map(|&at| {
        let (x, y) = coordinates(at);
        OfferEvent::Motion { x, y }
    }));
    offers.push(OfferEvent::Drop);
    offers.push(OfferEvent::Data {
        data: data.into_bytes(),
        mime_type: mime,
    });
    let mut ui = sidebar(app);
    ui.simulate(
        offers
            .into_iter()
            .map(|offer| Event::Dnd(DndEvent::Offer(Some(app.nav_drag_id.0), offer))),
    );
    app_messages(ui)
        .into_iter()
        .filter(|m| !matches!(m, Message::DndEnterNav(_) | Message::DndExitNav))
        .collect()
}

/// Delivers a drop which must go into the entry `into`, and checks the operation.
fn assert_goes_into(
    app: &mut App,
    messages: Vec<Message>,
    path: &Path,
    into: (&str, PathBuf),
    action: DndAction,
) {
    assert!(
        matches!(
            messages.as_slice(),
            [Message::DndDropNav(e, Some(_), a)]
                if *e == entity(app, into.0) && *a == action
        ),
        "{messages:?}"
    );
    deliver(app, messages);
    let (_, (operation, _)) = app.pending_operations.pop_last().expect("an operation");
    match operation {
        Operation::Copy { paths, to, .. } if action == DndAction::Copy => {
            assert_eq!((paths, to), (vec![path.to_path_buf()], into.1));
        }
        Operation::Move { paths, to, .. } if action == DndAction::Move => {
            assert_eq!((paths, to), (vec![path.to_path_buf()], into.1));
        }
        other => panic!("unexpected {other:?} for {action:?}"),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn dropping_a_move_on_a_fifo_favorite_fails_without_a_writer() {
    use std::os::unix::fs::FileTypeExt;

    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    let fifo = fixture.path("bravo");
    fs::remove_dir(&fifo).unwrap();
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: c_path is a valid C string in the disposable fixture.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let source = fixture.path("note");
    fs::write(&source, "keep").unwrap();

    let messages = drop_files(
        &app,
        std::slice::from_ref(&source),
        &[bounds(&app, "bravo").center()],
        DndAction::Move,
    );
    let [message @ Message::DndDropNav(entity_id, Some(_), DndAction::Move)] = messages.as_slice()
    else {
        panic!("expected a move drop on the favorite: {messages:?}");
    };
    assert_eq!(*entity_id, entity(&app, "bravo"));
    let mut actions =
        cosmic::iced::runtime::task::into_stream(app.update(message.clone())).unwrap();
    let pending = app.pending_operation_id - 1;
    assert!(
        matches!(&app.pending_operations[&pending].0, Operation::Move { to, .. } if to == &fifo)
    );
    let error = fixture.runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), actions.next())
            .await
            .expect("the move drop must finish without a FIFO writer")
    });
    let Some(cosmic::iced::runtime::Action::Output(cosmic::Action::App(Message::PendingError(
        id,
        error,
    )))) = error
    else {
        panic!("expected a destination error: {error:?}");
    };
    assert_eq!(id, pending);
    assert!(
        error.to_string().contains("invalid move destination"),
        "{error}"
    );
    assert_eq!(fs::read(source).unwrap(), b"keep");
    assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
}

#[test]
fn in_split_view_files_go_into_the_favorite_and_resting_opens_it_in_the_focused_pane() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    let _ = app.update_and_answer(Message::SplitToggle);
    let [left, right] = app.split_panes().expect("split view is on").panes;
    let _ = app.update_and_answer(Message::TabMessage(
        Some(right),
        tab::Message::Location(Location::Path(fixture.path("echo"))),
    ));
    let location =
        |app: &App, pane: Entity| app.tab_model.data::<Tab>(pane).unwrap().location.clone();
    let note = fixture.path("note.txt");
    fs::write(&note, "note").unwrap();
    let on_bravo = bounds(&app, "bravo").center();

    for focus in [left, right] {
        let _ = app.update(Message::SplitFocus(focus));
        let messages = drop_files(
            &app,
            std::slice::from_ref(&note),
            &[on_bravo],
            DndAction::Move,
        );
        assert_goes_into(
            &mut app,
            messages,
            &note,
            ("bravo", fixture.path("bravo")),
            DndAction::Move,
        );
        assert!(app.tab_model.is_active(focus));
        assert_eq!(location(&app, left), Location::Path(fixture.path("alpha")));
        assert_eq!(location(&app, right), Location::Path(fixture.path("echo")));
    }

    // Resting on a favorite opens it in the focused pane; the other keeps its folder
    let _ = app.update(Message::DndEnterNav(entity(&app, "bravo")));
    let (hovered, since) = app.nav_dnd_hover.clone().expect("the favorite is hovered");
    app.nav_dnd_hover = Some((hovered.clone(), since.checked_sub(HOVER_DURATION).unwrap()));
    let _ = app.update_and_answer(Message::DndHoverLocTimeout(hovered));
    assert_eq!(location(&app, right), Location::Path(fixture.path("bravo")));
    assert_eq!(location(&app, left), Location::Path(fixture.path("alpha")));
    assert!(app.tab_model.is_active(right));
    assert!(note.exists(), "the moves were only queued");
}

#[test]
fn files_dropped_on_an_entry_go_into_it_and_folders_dropped_between_become_favorites() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let note = fixture.path("note.txt");
    fs::write(&note, "note").unwrap();
    let echo = fixture.path("echo");
    let alpha_row = bounds(&app, "alpha");
    let bravo_row = bounds(&app, "bravo");
    let on_alpha = alpha_row.center();
    let on_bravo = bravo_row.center();
    // Between the two favorites: on the edge of a row and in the gap under it
    let edge = Point::new(on_bravo.x, bravo_row.y + 2.0);
    let gap = Point::new(
        on_bravo.x,
        f32::midpoint(alpha_row.y + alpha_row.height, bravo_row.y),
    );
    assert!(!alpha_row.contains(gap) && !bravo_row.contains(gap));
    let bravo = || ("bravo", fixture.path("bravo"));

    // On an entry: copy or move into it, folders too
    for (path, action) in [
        (&note, DndAction::Copy),
        (&echo, DndAction::Copy),
        (&note, DndAction::Move),
    ] {
        let messages = drop_files(&app, std::slice::from_ref(path), &[on_bravo], action);
        assert_goes_into(&mut app, messages, path, bravo(), action);
    }

    // A file on the edge of a row still goes into it, also after crossing a gap
    for route in [
        &[edge][..],
        &[on_alpha, gap, edge],
        &[on_bravo, gap, on_bravo],
        &[gap, on_bravo],
    ] {
        let messages = drop_files(&app, std::slice::from_ref(&note), route, DndAction::Move);
        assert_goes_into(&mut app, messages, &note, bravo(), DndAction::Move);
    }
    // A file released in a gap goes nowhere, not into the entry it came from
    for route in [&[gap][..], &[on_alpha, gap]] {
        let messages = drop_files(&app, std::slice::from_ref(&note), route, DndAction::Move);
        assert!(messages.is_empty(), "{messages:?}");
    }
    assert_eq!(fixture.saved_names(), START);

    // A folder between favorites becomes a favorite there, and is not moved
    let expected = ["alpha", "echo", "bravo", "gone", "Delta share"];
    for route in [&[edge][..], &[gap], &[on_alpha, gap]] {
        let mut app = fixture.start("alpha");
        let messages = drop_files(&app, std::slice::from_ref(&echo), route, DndAction::Move);
        assert!(
            matches!(messages.as_slice(), [Message::NavFolderDrop(1, _)]),
            "{route:?}: {messages:?}"
        );
        deliver(&mut app, messages);
        assert_eq!(fixture.saved_names(), expected);
        assert_eq!(row_names(&app), expected);
        assert!(app.pending_operations.is_empty());
        assert!(echo.is_dir());
        let mut config = fixture.saved();
        let mut favorites = config.favorites.clone();
        favorites.remove(1);
        config.set_favorites(&fixture.handler(), favorites).unwrap();
    }

    // One that already is a favorite stays where it is
    let mut app = fixture.start("alpha");
    let messages = drop_files(
        &app,
        &[fixture.path("bravo")],
        &[above(alpha_row)],
        DndAction::Copy,
    );
    deliver(&mut app, messages);
    let at_top = Point::new(on_alpha.x, alpha_row.y + 2.0);
    let messages = drop_files(&app, &[fixture.path("bravo")], &[at_top], DndAction::Copy);
    assert!(
        matches!(messages.as_slice(), [Message::NavFolderDrop(0, _)]),
        "{messages:?}"
    );
    deliver(&mut app, messages);
    assert_eq!(fixture.saved_names(), START);
}

#[test]
fn a_file_drag_between_favorites_shows_where_the_folder_goes() {
    let fixture = Fixture::new();
    let app = fixture.start("alpha");
    let tmp = tempfile::tempdir().unwrap();
    let alpha_row = bounds(&app, "alpha");
    let (x, y) = (
        f64::from(alpha_row.center_x()),
        f64::from(alpha_row.y + alpha_row.height + 2.0),
    );
    let offer = |id, offer| Event::Dnd(DndEvent::Offer(id, offer));
    let id = Some(app.nav_drag_id.0);
    let enter = || OfferEvent::Enter {
        x,
        y,
        mime_types: vec!["text/uri-list".to_string()],
        surface: DndSurface(Arc::new(NoSurface)),
    };

    let mut ui = sidebar(&app);
    assert!(render(&mut ui, tmp.path(), "no-drag"));
    // Over a gap, until the drag leaves the window or the favorites
    for (destination, leave) in [
        (None, OfferEvent::Leave),
        (id, OfferEvent::LeaveDestination),
    ] {
        ui.simulate([offer(id, enter())]);
        assert!(!render(&mut ui, tmp.path(), "no-drag"));
        ui.simulate([offer(destination, leave)]);
        assert!(render(&mut ui, tmp.path(), "no-drag"));
    }
}

#[test]
fn a_folder_dropped_between_favorites_leaves_no_row_highlighted() {
    let fixture = Fixture::new();
    // No favorite is selected, so a highlighted row stands out
    let app = fixture.start("echo");
    let tmp = tempfile::tempdir().unwrap();
    let id = Some(app.nav_drag_id.0);
    // A new favorite, and one which already is a favorite and changes nothing
    for (folder, row, slot) in [("echo", "bravo", 1), ("bravo", "alpha", 0)] {
        let row = bounds(&app, row);
        let (x, y) = (f64::from(row.center_x()), f64::from(row.y + 2.0));
        let mime = "text/uri-list".to_string();
        let url = url::Url::from_file_path(fixture.path(folder)).unwrap();
        let offers = [
            OfferEvent::Enter {
                x,
                y,
                mime_types: vec![mime.clone()],
                surface: DndSurface(Arc::new(NoSurface)),
            },
            OfferEvent::SelectedAction(DndAction::Move),
            OfferEvent::Motion { x, y },
            OfferEvent::Drop,
            OfferEvent::Data {
                data: format!("{url}\r\n").into_bytes(),
                mime_type: mime,
            },
        ];

        let mut ui = sidebar(&app);
        assert!(render(&mut ui, tmp.path(), "no-drag"));
        ui.simulate(offers.map(|offer| Event::Dnd(DndEvent::Offer(id, offer))));
        assert!(render(&mut ui, tmp.path(), "no-drag"), "{folder}");

        let drops: Vec<Message> = app_messages(ui)
            .into_iter()
            .filter(|m| matches!(m, Message::NavFolderDrop(..) | Message::DndDropNav(..)))
            .collect();
        assert!(
            matches!(drops.as_slice(), [Message::NavFolderDrop(s, _)] if *s == slot),
            "{folder}: {drops:?}"
        );
    }
}

#[test]
fn other_windows_show_the_new_order_once_and_completely() {
    let fixture = Fixture::new();
    let mut first = fixture.start("alpha");
    let mut second = fixture.start("bravo");
    let bravo = entity(&second, "bravo");
    assert_eq!(second.nav_model.active(), bravo);

    // A rename left open in the second window must still hit the same favorite
    let delta = second.config.favorites[3].clone();
    let _ = second.dialog_pages.push_back(
        DialogPage::ChangeSidebarLabel {
            favorite: delta,
            label: "Archive".into(),
        },
        None,
    );

    let gone = entity(&first, "gone");
    let _ = first.update(Message::NavFavoriteMove(gone, FavoriteMove::ToRow(0)));
    // What the config watcher of the second window delivers
    let _ = second.update(Message::Config(fixture.saved()));

    let expected = ["gone", "alpha", "bravo", "Delta share"];
    assert_eq!(row_names(&second), expected);
    assert_eq!(second.config.favorites, first.config.favorites);
    assert_eq!(second.nav_model.active(), entity(&second, "bravo"));
    let tab = second
        .tab_model
        .data::<Tab>(second.tab_model.active())
        .unwrap();
    assert_eq!(tab.location, Location::Path(fixture.path("bravo")));

    let _ = second.update(Message::DialogComplete);
    assert_eq!(fixture.saved_names(), ["gone", "alpha", "bravo", "Archive"]);
}

/// Searches the folder shown in `app` for `query` and keeps it in the sidebar as `name`.
fn save_search(app: &mut App, query: &str, name: &str) {
    let _ = app.update(Message::SearchInput(query.to_string()));
    let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
    assert!(tab.can_save_search(), "{:?}", tab.location);
    let _ = app.update(Message::SaveSearch(None));
    let Some(DialogPage::SaveSearch { search, replace }) = app.dialog_pages.front().cloned() else {
        panic!("no save dialog");
    };
    assert_eq!((search.name.as_str(), &replace), (query.trim(), &None));
    let _ = app.update(Message::DialogUpdate(DialogPage::SaveSearch {
        search: SavedSearch {
            name: name.to_string(),
            ..search
        },
        replace,
    }));
    let _ = app.update(Message::DialogComplete);
}

/// Clicks the sidebar row `name` and opens what it sends.
fn open_row(app: &mut App, name: &str) {
    let at = bounds(app, name).center();
    let mut ui = sidebar(app);
    click(&mut ui, at);
    let selected: Vec<Entity> = ui
        .into_messages()
        .filter_map(|message| match message {
            cosmic::Action::Cosmic(cosmic::app::Action::NavBar(entity)) => Some(entity),
            _ => None,
        })
        .collect();
    assert_eq!(selected, [entity(app, name)]);
    let _ = app.on_nav_select(selected[0]);
    let _ = app.answer();
}

/// The search shown in the active tab, and the start of its run.
fn shown_search(app: &App) -> (SearchLocation, String, Instant) {
    let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
    let Location::Search(scope, term, _, start) = &tab.location else {
        panic!("no search shown: {:?}", tab.location);
    };
    (scope.clone(), term.clone(), *start)
}

/// File names the search shown in the active tab finds when it runs now.
fn run_shown_search(app: &App) -> Vec<String> {
    let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
    let Location::Search(scope, term, show_hidden, _) = &tab.location else {
        panic!("no search shown: {:?}", tab.location);
    };
    let found = std::sync::Mutex::new(Vec::new());
    crate::scan::scan_search(
        scope,
        term,
        *show_hidden,
        None,
        &std::sync::atomic::AtomicBool::new(false),
        &crate::scan::SearchProgress::default(),
        |item, _| {
            if let crate::item::SearchItem::Path(path, ..) = item {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                found.lock().unwrap().push(name);
            }
            true
        },
    );
    let mut found = found.into_inner().unwrap();
    found.sort();
    found
}

/// Every folder and file below `dir` with its contents and modification time.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut entries = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            if path.is_dir() {
                folders.push(path.clone());
                entries.push((path, Vec::new(), modified));
            } else {
                let data = fs::read(&path).unwrap();
                entries.push((path, data, modified));
            }
        }
    }
    entries.sort();
    entries
}

#[test]
fn a_saved_search_finds_new_matches_each_time_it_is_opened() {
    let fixture = Fixture::new();
    let alpha = fixture.path("alpha");
    fs::write(alpha.join("report-1.txt"), "first").unwrap();
    fs::write(alpha.join("report-1.pdf"), "not text").unwrap();
    fs::write(alpha.join("notes.txt"), "notes").unwrap();
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    save_search(&mut app, "report type:txt", "Text reports");

    let saved = fixture.saved().saved_searches;
    let canonical = fs::canonicalize(&alpha).unwrap();
    assert_eq!(
        saved,
        [SavedSearch {
            name: "Text reports".into(),
            scope: SearchLocation::Path(canonical.clone()),
            query: "report type:txt".into(),
        }]
    );
    // The tab showing the search highlights its new row
    assert_eq!(app.nav_model.active(), entity(&app, "Text reports"));

    // A new window, as after a restart, lists it below the favorites and above Trash
    let mut app = fixture.start("bravo");
    let position = |name: &str| app.nav_model.position(entity(&app, name)).unwrap();
    assert_eq!(position("Text reports"), position("Delta share") + 1);
    assert_eq!(position(&fl!("trash")), position("Text reports") + 1);
    assert_eq!(app.nav_model.active(), entity(&app, "bravo"));

    // With `KTASK_ARTIFACT_DIR` set, the sidebar is saved there as evidence
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let mut ui = sidebar(&app);
        render(&mut ui, Path::new(&artifacts), "saved-search-sidebar");
    }
    open_row(&mut app, "Text reports");
    let (scope, term, first_run) = shown_search(&app);
    assert_eq!(
        (scope, term.as_str()),
        (SearchLocation::Path(canonical), "report type:txt")
    );
    assert_eq!(app.nav_model.active(), entity(&app, "Text reports"));
    assert_eq!(run_shown_search(&app), ["report-1.txt"]);

    // New matches, also in a new subfolder, and a file that no longer matches
    fs::create_dir(alpha.join("sub")).unwrap();
    fs::write(alpha.join("sub").join("report-2.txt"), "second").unwrap();
    fs::write(alpha.join("report-3.txt"), "third").unwrap();
    fs::rename(alpha.join("report-1.txt"), alpha.join("old-1.txt")).unwrap();

    // Opened again from elsewhere and while it is still shown, it runs anew each time:
    // the tab searches once for every start time
    for from in [Some("bravo"), None] {
        let (_, _, previous) = shown_search(&app);
        if let Some(from) = from {
            open_row(&mut app, from);
            assert!(matches!(
                app.tab_model
                    .data::<Tab>(app.tab_model.active())
                    .unwrap()
                    .location,
                Location::Path(_)
            ));
        }
        open_row(&mut app, "Text reports");
        let (_, _, run) = shown_search(&app);
        assert!(run > previous && previous >= first_run, "{from:?}");
        assert_eq!(run_shown_search(&app), ["report-2.txt", "report-3.txt"]);
    }
    // Neither the favorites nor the saved search changed by opening it
    assert_eq!(fixture.saved_names(), START);
    assert_eq!(fixture.saved().saved_searches.len(), 1);
}

#[test]
fn removing_a_saved_search_forgets_it_and_leaves_its_files() {
    let fixture = Fixture::new();
    let alpha = fixture.path("alpha");
    fs::create_dir(alpha.join("sub")).unwrap();
    for (name, data) in [
        ("report-1.txt", "first"),
        ("sub/report-2.txt", "second"),
        ("notes.txt", "notes"),
    ] {
        fs::write(alpha.join(name), data).unwrap();
    }
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    save_search(&mut app, "report", "Reports");
    open_row(&mut app, "Reports");
    assert_eq!(run_shown_search(&app), ["report-1.txt", "report-2.txt"]);
    let folders = ["alpha", "bravo", "delta", "echo"];
    let before: Vec<_> = folders.map(|f| tree(&fixture.path(f))).into();

    // Its context menu offers opening, renaming and removing it, and nothing that
    // would act on files
    let entries: Vec<NavMenuAction> = menu_entries(&app, "Reports")
        .into_iter()
        .map(|(_, action)| action)
        .collect();
    let row = entity(&app, "Reports");
    assert_eq!(
        entries,
        [
            NavMenuAction::OpenInNewTab(row),
            NavMenuAction::OpenInSplitView(row),
            NavMenuAction::ChangeSidebarLabel(row),
            NavMenuAction::RemoveFromSidebar(row),
        ]
    );
    // A second window sees the removal too
    let mut other = fixture.start("bravo");
    assert!(row_named(&other, "Reports"));

    let _ = app.update(Message::NavMenuAction(NavMenuAction::RemoveFromSidebar(
        row,
    )));
    assert!(fixture.saved().saved_searches.is_empty());
    assert!(!row_named(&app, "Reports"));
    let _ = other.update(Message::Config(fixture.saved()));
    assert!(!row_named(&other, "Reports"));

    let after: Vec<_> = folders.map(|f| tree(&fixture.path(f))).into();
    assert_eq!(after, before);
    assert_eq!(fixture.saved_names(), START);
    // The tab keeps showing the results it found
    assert_eq!(shown_search(&app).1, "report");
}

fn row_named(app: &App, name: &str) -> bool {
    app.nav_model
        .iter()
        .any(|e| app.nav_model.text(e) == Some(name))
}

#[test]
fn a_saved_search_is_kept_once_and_can_be_renamed() {
    let fixture = Fixture::new();
    fs::write(fixture.path("alpha").join("report.txt"), "report").unwrap();
    let mut app = fixture.start("alpha");
    let _runtime = fixture.runtime.enter();
    let can_save = |app: &App| {
        app.tab_model
            .data::<Tab>(app.tab_model.active())
            .unwrap()
            .can_save_search()
    };
    assert!(!can_save(&app));
    let _ = app.update(Message::SearchInput("  ".into()));
    assert!(!can_save(&app));
    let _ = app.update(Message::SaveSearch(None));
    assert!(app.dialog_pages.front().is_none());

    save_search(&mut app, "report", "Reports");
    // Saving the same search again renames it instead of adding it twice
    save_search(&mut app, "report", "Again");
    let names = |fixture: &Fixture| -> Vec<String> {
        fixture
            .saved()
            .saved_searches
            .into_iter()
            .map(|search| search.name)
            .collect()
    };
    assert_eq!(names(&fixture), ["Again"]);

    let row = entity(&app, "Again");
    let _ = app.update(Message::NavMenuAction(NavMenuAction::ChangeSidebarLabel(
        row,
    )));
    let Some(DialogPage::SaveSearch { search, replace }) = app.dialog_pages.front().cloned() else {
        panic!("no rename dialog");
    };
    assert_eq!(replace.as_ref(), Some(&search));
    // An empty name is not saved
    let rename = |name: &str| {
        Message::DialogUpdate(DialogPage::SaveSearch {
            search: SavedSearch {
                name: name.to_string(),
                ..search.clone()
            },
            replace: replace.clone(),
        })
    };
    let _ = app.update(rename("  "));
    let _ = app.update(Message::DialogComplete);
    assert_eq!(names(&fixture), ["Again"]);

    let _ = app.update(Message::NavMenuAction(NavMenuAction::ChangeSidebarLabel(
        row,
    )));
    let _ = app.update(rename(" Renamed "));
    let _ = app.update(Message::DialogComplete);
    assert_eq!(names(&fixture), ["Renamed"]);
    assert_eq!(fixture.saved().saved_searches[0].query, "report");
    open_row(&mut app, "Renamed");
    assert_eq!(run_shown_search(&app), ["report.txt"]);
}

#[cfg(feature = "gvfs")]
#[test]
fn a_drive_mounted_on_a_favorite_has_one_row() {
    let fixture = Fixture::new();
    let mut app = fixture.start("alpha");
    let key = MounterKey("test");
    let rows = |app: &App, path: &Path| -> Vec<(String, bool, bool)> {
        app.nav_model
            .iter()
            .filter(|&e| {
                app.nav_model.data::<Location>(e) == Some(&Location::Path(path.to_path_buf()))
            })
            .map(|e| {
                (
                    app.nav_model.text(e).unwrap().to_string(),
                    app.nav_model.data::<FavoriteIndex>(e).is_some(),
                    app.nav_model.data::<MounterData>(e).is_some() && app.nav_model.is_closable(e),
                )
            })
            .collect()
    };
    let (bravo, delta, inner) = (
        fixture.path("bravo"),
        fixture.path("delta"),
        fixture.path("bravo/inner"),
    );

    let _ = app.update(Message::MounterItems(
        key,
        vec![
            MounterItem::mounted_at("bravo", &bravo),
            MounterItem::mounted_at("remote:", &delta),
            MounterItem::mounted_at("inner", &inner),
        ],
    ));

    assert_eq!(rows(&app, &bravo), [("bravo".to_string(), true, true)]);
    assert_eq!(
        rows(&app, &delta),
        [("Delta share".to_string(), true, true)]
    );
    assert_eq!(rows(&app, &inner), [("inner".to_string(), false, true)]);
    assert_eq!(row_names(&app), START);

    let _ = app.update(Message::MounterItems(key, Vec::new()));
    assert_eq!(rows(&app, &bravo), [("bravo".to_string(), true, false)]);
}
