use super::*;
use crate::config::Favorite;
use crate::test_window::{DrawnWindow, SIZE, pressed, released};
use cosmic::iced::{Point, mouse};
use std::fs;

/// Sends `event` as the running window does, and returns what was published.
fn send(window: &mut DrawnWindow<App>, event: Event) -> Vec<Message> {
    let (published, status) = window.send(event.clone(), Point::new(SIZE.width - 1.0, 1.0));
    let mut messages: Vec<_> = published
        .into_iter()
        .filter_map(|message| match message {
            cosmic::Action::App(message) => Some(message),
            _ => None,
        })
        .collect();
    // The listing tells its size as it is drawn
    messages.retain(|message| !matches!(message, Message::TabMessage(tab::Message::Resize(_))));
    // The subscription of the chooser
    if let Event::Keyboard(KeyEvent::KeyPressed {
        key,
        physical_key,
        modifiers,
        text,
        ..
    }) = event
    {
        match status {
            cosmic::iced::event::Status::Ignored => {
                messages.push(Message::Key(modifiers, key, physical_key, text));
            }
            cosmic::iced::event::Status::Captured if key == Key::Named(Named::Escape) => {
                messages.push(Message::Escape);
            }
            cosmic::iced::event::Status::Captured => {}
        }
    }
    for message in &messages {
        let task = window.cosmic.app.update(message.clone());
        window.run(task);
    }
    messages
}

fn tap(window: &mut DrawnWindow<App>, key: Key) -> Vec<Message> {
    let mut messages = send(window, pressed(key.clone(), Modifiers::empty()));
    messages.extend(send(window, released(key, Modifiers::empty())));
    messages
}

/// A drawn chooser on `root` with `favorites` in its sidebar.
fn chooser(root: &Path, kind: DialogKind, favorites: Vec<Favorite>) -> DrawnWindow<App> {
    let id = window::Id::unique();
    let flags = Flags {
        kind,
        path_opt: Some(root.to_path_buf()),
        window_id: id,
        config_handler: None,
        config: Config {
            show_recents: false,
            favorites,
            ..Config::default()
        },
        state_handler: None,
        state: State::default(),
    };
    let (mut window, start) = DrawnWindow::<App>::new(flags, id);
    for message in ask::messages_of(start) {
        window.cosmic.app.update_and_settle(message);
    }
    window
}

#[test]
fn keys_do_nothing_behind_an_open_question() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("report.txt");
    fs::write(&file, "fixture").unwrap();
    let kind = DialogKind::SaveFile {
        filename: "report.txt".into(),
    };
    let mut window = chooser(temp.path(), kind, Vec::new());
    let app = &mut window.cosmic.app;

    // The name field behind the question keeps the focus it has
    let name_field = app.filename_id.clone();
    window.operate(cosmic::iced::core::widget::operation::focusable::focus(
        name_field,
    ));
    let messages = tap(&mut window, Key::Character("x".into()));
    assert!(
        matches!(messages[..], [Message::Filename(_)]),
        "{messages:?}"
    );

    let task = window.cosmic.app.update(Message::NewFolder);
    window.run(task);
    assert!(!window.cosmic.app.dialog_pages.is_empty());
    // As a click beside the field of the question does
    window.operate(cosmic::iced::core::widget::operation::focusable::unfocus());
    window.operate(cosmic::iced::core::widget::operation::focusable::focus(
        widget::Id::unique(),
    ));
    for key in [
        Key::Named(Named::Enter),
        Key::Named(Named::Delete),
        Key::Character("y".into()),
    ] {
        let messages = tap(&mut window, key);
        assert!(
            matches!(messages[..], [Message::DialogKey(..)]),
            "{messages:?}"
        );
    }
    assert!(window.cosmic.app.result_opt.is_none());

    tap(&mut window, Key::Named(Named::Escape));
    assert!(window.cosmic.app.dialog_pages.is_empty());
    assert!(window.cosmic.app.result_opt.is_none());
}

#[test]
fn enter_that_answers_a_question_does_not_go_to_the_pinned_folder_clicked_before() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let pinned = temp.path().join("pinned");
    fs::create_dir(&pinned).unwrap();
    let mut window = chooser(
        temp.path(),
        DialogKind::OpenFile,
        vec![Favorite::Path(pinned)],
    );
    // The pinned folder is the only row. The sidebar draws its own labels; the row is found
    // by what takes a drop on it
    assert_eq!(window.cosmic.app.nav_model.len(), 1);
    let mut places = window.drop_places();
    places.retain(|place| place.height < 40.0 && place.x < SIZE.width / 3.0);
    let at = places[0].center();
    for event in [
        mouse::Event::CursorMoved { position: at },
        mouse::Event::ButtonPressed(mouse::Button::Left),
        mouse::Event::ButtonReleased(mouse::Button::Left),
    ] {
        window.send(Event::Mouse(event), at);
    }
    let enter = Key::Named(Named::Enter);
    let goes_to_a_row = |published: &[cosmic::Action<Message>]| {
        published.iter().any(|message| {
            matches!(
                message,
                cosmic::Action::Cosmic(cosmic::app::Action::NavBar(_))
            )
        })
    };
    let tap_enter = |window: &mut DrawnWindow<App>| {
        let (mut published, _) = window.send(pressed(enter.clone(), Modifiers::empty()), at);
        for message in &published {
            if let cosmic::Action::App(message) = message {
                window.cosmic.app.update_and_settle(message.clone());
            }
        }
        published.extend(
            window
                .send(released(enter.clone(), Modifiers::empty()), at)
                .0,
        );
        published
    };
    assert!(goes_to_a_row(&tap_enter(&mut window)), "no row is focused");

    let task = window.cosmic.app.update(Message::NewFolder);
    window.run(task);
    let (typed, _) = window.send(pressed(Key::Character("x".into()), Modifiers::empty()), at);
    for message in typed {
        if let cosmic::Action::App(message) = message {
            window.cosmic.app.update_and_settle(message);
        }
    }
    let published = tap_enter(&mut window);
    assert!(window.cosmic.app.dialog_pages.is_empty(), "{published:?}");
    assert!(!goes_to_a_row(&published), "{published:?}");
    assert!(goes_to_a_row(&tap_enter(&mut window)));
}
