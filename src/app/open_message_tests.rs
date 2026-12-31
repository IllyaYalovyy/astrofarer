use super::extract_tests::select;
use super::*;
use crate::test_window::{DrawnWindow, SIZE, pressed, released, repeated};
use cosmic::iced::Point;
use cosmic::iced::core::widget::operation::focusable;
use cosmic::iced::keyboard::key::Named;
use cosmic::iced::mouse;
use cosmic::widget::menu::key_bind::Modifier;

/// A window on a folder with a text file and a folder in it, both selected, and both pinned
/// to the sidebar.
struct Fixture {
    window: DrawnWindow<App>,
    // Removed after the window
    dir: tempfile::TempDir,
}

/// What the widgets published, and the key if none took it.
type Published = Vec<cosmic::Action<Message>>;

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("pinned")).unwrap();
        fs::write(dir.path().join("report.txt"), "text").unwrap();
        let config = Config {
            favorites: ["pinned", "report.txt"]
                .map(|name| Favorite::Path(dir.path().join(name)))
                .to_vec(),
            ..Config::default()
        };
        let flags = Flags {
            config_handler: None,
            config,
            state_handler: None,
            state: State::default(),
            locations: vec![Location::Path(dir.path().to_path_buf())],
            uris: Vec::new(),
        };
        let (mut window, _) = DrawnWindow::<App>::new(flags, window::Id::unique());
        let app = &mut window.cosmic.app;
        let _ = app.answer();
        let _ = app.update_nav_model();
        select(app, dir.path(), "");
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = true;
        }
        assert_eq!(tab.selected_locations().len(), 2);
        Self { window, dir }
    }

    fn app(&mut self) -> &mut App {
        &mut self.window.cosmic.app
    }

    fn update(&mut self, message: Message) {
        let task = self.app().update_and_answer(message);
        self.window.run(task);
    }

    /// What `event` makes the running window publish, from the widgets first and then from
    /// the subscriptions. Nothing is handled, so nothing can be opened.
    fn publish(&mut self, event: Event, at: Point) -> Published {
        let (mut published, status) = self.window.send(event.clone(), at);
        if status == event::Status::Ignored
            && let Event::Keyboard(KeyEvent::KeyPressed {
                key,
                physical_key,
                modifiers,
                text,
                ..
            }) = event
        {
            let id = self.window.id;
            let message = Message::Key(id, modifiers, key, physical_key, text);
            published.push(cosmic::Action::App(message));
        }
        published
    }

    /// Presses and releases `key` and handles what that publishes. Sidebar rows that are
    /// activated are only reported.
    fn key(&mut self, key: Key, modifiers: Modifiers) -> Published {
        let events = [pressed(key.clone(), modifiers), released(key, modifiers)];
        let mut all = Vec::new();
        for event in events {
            let published = self.publish(event, Point::ORIGIN);
            for message in &published {
                if let cosmic::Action::App(message) = message {
                    let moves_focus = matches!(message, Message::DialogKey(..));
                    let task = self.app().update_and_answer(message.clone());
                    // Other tasks do the file operations
                    if moves_focus {
                        self.window.run(task);
                    }
                }
            }
            all.extend(published);
        }
        all
    }

    fn click(&mut self, at: Point) -> Published {
        let mut published = Vec::new();
        for event in [
            mouse::Event::CursorMoved { position: at },
            mouse::Event::ButtonPressed(mouse::Button::Left),
            mouse::Event::ButtonReleased(mouse::Button::Left),
        ] {
            published.extend(self.publish(Event::Mouse(event), at));
        }
        published
    }

    /// Clicks the sidebar row of the pinned `name`, which keeps the focus.
    fn click_pinned(&mut self, name: &str) {
        let app = &self.window.cosmic.app;
        let entity = app
            .nav_model
            .iter()
            .find(|&entity| app.nav_model.text(entity) == Some(name))
            .unwrap();
        let row = usize::from(app.nav_model.position(entity).unwrap());
        let rows = app.nav_model.len();
        let mut places = self.window.drop_places();
        places.retain(|place| place.height < 40.0 && place.x < SIZE.width / 3.0);
        assert_eq!(places.len(), rows, "{places:?}");
        self.click(places[row].center());
    }

    /// Whether the focused row of the sidebar opens on Enter.
    fn sidebar_takes_enter(&mut self) -> bool {
        let enter = Key::Named(Named::Enter);
        let mut published = self.publish(pressed(enter.clone(), Modifiers::empty()), Point::ORIGIN);
        published.extend(self.publish(released(enter, Modifiers::empty()), Point::ORIGIN));
        activates_a_row(&published)
    }
}

fn activates_a_row(published: &Published) -> bool {
    published.iter().any(|message| {
        matches!(
            message,
            cosmic::Action::Cosmic(cosmic::app::Action::NavBar(_))
        )
    })
}

/// Every key that does something, one that types, and some that widgets act on.
fn keys(app: &App) -> Vec<(Modifiers, Key)> {
    let mut keys: Vec<_> = app
        .key_binds
        .iter()
        // These close or open a window, which a test cannot do
        .filter(|(_, action)| !matches!(action, Action::WindowClose | Action::WindowNew))
        .map(|(key_bind, _)| {
            let modifiers = key_bind.modifiers.iter().map(|modifier| match modifier {
                Modifier::Super => Modifiers::LOGO,
                Modifier::Ctrl => Modifiers::CTRL,
                Modifier::Alt => Modifiers::ALT,
                Modifier::Shift => Modifiers::SHIFT,
            });
            let modifiers = modifiers.fold(Modifiers::empty(), |all, one| all | one);
            (modifiers, key_bind.key.clone())
        })
        .collect();
    keys.push((Modifiers::empty(), Key::Character("f".into())));
    // Reorders the focused favorite
    let reorder = Modifiers::CTRL | Modifiers::SHIFT;
    keys.push((reorder, Key::Named(Named::ArrowDown)));
    keys
}

/// What a key could have changed behind the message.
fn state(app: &App) -> impl PartialEq + std::fmt::Debug + use<> {
    let tab = app.tab_model.active_data::<Tab>().unwrap();
    (
        (tab.location.clone(), tab.visiting.is_some()),
        (tab.selected_locations(), tab.gallery, tab.config.view),
        (
            tab.edit_location.as_ref().map(|edit| edit.location.clone()),
            app.search_get().map(str::to_string),
        ),
        (app.tab_model.iter().count(), app.pending_operations.len()),
        (app.config.favorites.clone(), app.core.window.show_context),
        app.dialog_pages.pages.len(),
    )
}

fn open_failure(fixture: &mut Fixture) {
    let focus_id = fixture.app().dialog_text_input.clone();
    let page = DialogPage::FailedOperations(Vec::new());
    fixture.update(Message::DialogPush(page, Some(focus_id)));
}

fn no_key_passes_the_message(prepare: fn(&mut Fixture)) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut fixture = Fixture::new();
    prepare(&mut fixture);
    open_failure(&mut fixture);
    let before = state(fixture.app());

    let keys = keys(fixture.app());
    for (modifiers, key) in keys {
        let published = fixture.key(key.clone(), modifiers);
        assert!(
            matches!(published[..], [cosmic::Action::App(Message::DialogKey(..))]),
            "{modifiers:?} {key:?}: {published:?}"
        );
        assert_eq!(state(fixture.app()), before, "{modifiers:?} {key:?}");
    }

    fixture.key(Key::Named(Named::Escape), Modifiers::empty());
    assert!(fixture.app().dialog_pages.front().is_none());
}

#[test]
fn keys_do_nothing_behind_a_message() {
    no_key_passes_the_message(|_| {});
}

#[test]
fn keys_do_nothing_behind_a_message_after_a_click_on_a_pinned_file() {
    no_key_passes_the_message(|fixture| {
        fixture.click_pinned("report.txt");
        assert!(fixture.sidebar_takes_enter());
    });
}

#[test]
fn keys_do_nothing_behind_a_message_while_the_search_box_has_the_focus() {
    no_key_passes_the_message(|fixture| {
        let task = fixture.app().search_set_active(Some(String::new()));
        fixture.window.run(task);
        fixture.key(Key::Character("r".into()), Modifiers::empty());
        assert_eq!(fixture.app().search_get(), Some("r"));
    });
}

#[test]
fn keys_do_nothing_behind_a_message_while_the_path_bar_has_the_focus() {
    no_key_passes_the_message(|fixture| {
        let tab = fixture.app().tab_model.active_data::<Tab>().unwrap();
        let edit = tab.location.clone().into();
        let message = tab::Message::EditLocation(Some(edit));
        fixture.update(Message::TabMessage(None, message));
        let published = fixture.key(Key::Character("p".into()), Modifiers::empty());
        assert!(
            matches!(
                published[..],
                [cosmic::Action::App(Message::TabMessage(..))]
            ),
            "{published:?}"
        );
    });
}

/// A question with a focused button that closes it and touches no file.
fn ask(fixture: &mut Fixture) {
    let path = fixture.dir.path().join("gone");
    let page = DialogPage::FavoritePathError { path };
    let focus_id = FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone();
    fixture.update(Message::DialogPush(page, Some(focus_id)));
}

#[derive(Clone, Copy, Debug)]
enum Close {
    Enter,
    Escape,
    Mouse,
}

impl Fixture {
    /// Sends one event of Enter. What it publishes is handled while a message is shown;
    /// without one it is only returned, so that nothing gets opened.
    fn step(&mut self, event: Event) -> Published {
        let shown = self.app().dialog_pages.front().is_some();
        let published = self.publish(event, Point::ORIGIN);
        if shown {
            for message in &published {
                if let cosmic::Action::App(message) = message {
                    self.update(message.clone());
                }
            }
        }
        published
    }

    fn press(&mut self) -> Published {
        self.step(pressed(Key::Named(Named::Enter), Modifiers::empty()))
    }

    fn release(&mut self) -> Published {
        self.step(released(Key::Named(Named::Enter), Modifiers::empty()))
    }

    fn close(&mut self, how: Close) {
        match how {
            Close::Enter => {
                let mut published = self.press();
                published.extend(self.release());
                assert!(!activates_a_row(&published), "{published:?}");
            }
            Close::Escape => {
                self.key(Key::Named(Named::Escape), Modifiers::empty());
            }
            Close::Mouse => self.update(Message::DialogCancel),
        }
        assert!(self.app().dialog_pages.front().is_none());
    }

    /// With no message, the focused row opens once for each Enter.
    fn assert_the_row_opens_once(&mut self) {
        for _ in 0..2 {
            let press = self.press();
            assert!(!activates_a_row(&press), "{press:?}");
            let release = self.release();
            let rows = release.iter().filter(|message| {
                matches!(
                    message,
                    cosmic::Action::Cosmic(cosmic::app::Action::NavBar(_))
                )
            });
            assert_eq!(rows.count(), 1, "{release:?}");
        }
    }
}

/// An Enter in the file list asks a question, which takes its release. Answering it, and
/// whatever is asked next, opens nothing in the sidebar.
#[test]
fn enter_at_a_message_opens_nothing_after_an_enter_that_asked_a_question() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    for close in [Close::Enter, Close::Escape, Close::Mouse] {
        for clicked_before in [true, false] {
            eprintln!("{close:?}, clicked before: {clicked_before}");
            let mut fixture = Fixture::new();
            if clicked_before {
                fixture.click_pinned("report.txt");
            }
            let mut published = fixture.press();
            ask(&mut fixture);
            published.extend(fixture.release());
            assert!(!activates_a_row(&published), "{published:?}");
            fixture.close(close);
            if !clicked_before {
                fixture.click_pinned("report.txt");
            }
            ask(&mut fixture);
            fixture.close(Close::Enter);
            fixture.assert_the_row_opens_once();
        }
    }
}

/// The repeats of a held key reach the sidebar once the message is gone.
#[test]
fn enter_held_past_the_message_it_answered_opens_nothing() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut fixture = Fixture::new();
    fixture.click_pinned("report.txt");
    ask(&mut fixture);
    fixture.press();
    assert!(fixture.app().dialog_pages.front().is_none());
    let mut published = Vec::new();
    for _ in 0..2 {
        let enter = Key::Named(Named::Enter);
        published.extend(fixture.step(repeated(enter, Modifiers::empty())));
    }
    published.extend(fixture.release());
    assert!(!activates_a_row(&published), "{published:?}");
    fixture.assert_the_row_opens_once();
}

/// A clicked tab keeps the keyboard, also once another tab is shown.
#[test]
fn enter_that_answers_a_message_does_not_return_to_the_tab_clicked_before() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut fixture = Fixture::new();
    let first = fixture.app().tab_model.active();
    fixture.update(Message::TabNew);
    let second = fixture.app().tab_model.active();
    assert_ne!(first, second);
    let mut tabs = fixture.window.drop_places();
    // Right of the sidebar and above the path bar
    tabs.retain(|place| place.x > SIZE.width / 4.0 && place.y < 80.0 && place.height < 40.0);
    let tab = tabs
        .iter()
        .min_by(|a, b| a.x.total_cmp(&b.x))
        .expect("the tab bar");
    for message in fixture.click(Point::new(tab.x + 30.0, tab.center_y())) {
        if let cosmic::Action::App(message) = message {
            fixture.update(message);
        }
    }
    assert_eq!(fixture.app().tab_model.active(), first);
    fixture.key(Key::Named(Named::Tab), Modifiers::CTRL);
    assert_eq!(fixture.app().tab_model.active(), second);

    ask(&mut fixture);
    fixture.press();
    let release = fixture.release();
    assert!(fixture.app().dialog_pages.front().is_none());
    // Nothing asks for the clicked tab
    assert!(release.is_empty(), "{release:?}");

    // Without a message it goes to the clicked tab
    fixture.key(Key::Named(Named::Enter), Modifiers::empty());
    assert_eq!(fixture.app().tab_model.active(), first);
}

#[test]
fn tab_reaches_the_button_of_a_message() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut fixture = Fixture::new();
    fixture.click_pinned("report.txt");
    open_failure(&mut fixture);

    let tab = Key::Named(Named::Tab);
    fixture.key(tab, Modifiers::empty());
    let published = fixture.key(Key::Named(Named::Enter), Modifiers::empty());
    assert!(
        matches!(published[..], [cosmic::Action::App(Message::DialogCancel)]),
        "{published:?}"
    );
    assert!(fixture.app().dialog_pages.front().is_none());
}

/// The message is not drawn while the gallery is, so the keys are the gallery's.
#[test]
fn the_gallery_keeps_its_keys_while_a_message_waits_behind_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut fixture = Fixture::new();
    open_failure(&mut fixture);
    fixture
        .app()
        .tab_model
        .active_data_mut::<Tab>()
        .unwrap()
        .gallery = true;
    fixture.window.operate(focusable::unfocus());

    fixture.key(Key::Named(Named::Delete), Modifiers::empty());
    assert_eq!(fixture.app().pending_operations.len(), 1);
}
