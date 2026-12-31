//! A whole window drawn without a screen, for tests of what a key or a click reaches.

use cosmic::app::cosmic::Cosmic;
use cosmic::app::{Core, Task};
use cosmic::iced::core::clipboard::Null;
use cosmic::iced::core::keyboard::{self, Key, key};
use cosmic::iced::core::renderer::Headless;
use cosmic::iced::core::widget::Operation;
use cosmic::iced::core::widget::operation::Outcome;
use cosmic::iced::runtime::user_interface::{Cache, UserInterface};
use cosmic::iced::runtime::{Action, task::into_stream};
use cosmic::iced::{Event, Point, Size, event, mouse, window};
use cosmic::{Application, Renderer, Theme};
use iced_test::futures::futures::{StreamExt, executor::block_on};

pub const SIZE: Size = Size::new(1000.0, 700.0);

/// The window of an application with its widgets, which keep their state and focus between
/// events as in the running app.
pub struct DrawnWindow<A: Application> {
    pub cosmic: Cosmic<A>,
    pub id: window::Id,
    cache: Option<Cache>,
    renderer: Renderer,
}

impl<A: Application> DrawnWindow<A>
where
    A::Message: Send + 'static,
{
    pub fn new(flags: A::Flags, id: window::Id) -> (Self, Task<A::Message>) {
        let mut core = Core::default();
        core.set_main_window_id(Some(id));
        let (cosmic, task) = Cosmic::<A>::init((core, flags));
        let renderer = block_on(<Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .expect("headless renderer");
        let window = Self {
            cosmic,
            id,
            cache: Some(Cache::default()),
            renderer,
        };
        (window, task)
    }

    fn draw<T>(
        &mut self,
        with: impl FnOnce(
            &mut UserInterface<'_, cosmic::Action<A::Message>, Theme, Renderer>,
            &mut Renderer,
        ) -> T,
    ) -> T {
        let cache = self.cache.take().expect("cache");
        let mut ui =
            UserInterface::build(self.cosmic.view(self.id), SIZE, cache, &mut self.renderer);
        let result = with(&mut ui, &mut self.renderer);
        self.cache = Some(ui.into_cache());
        result
    }

    pub fn operate(&mut self, mut operation: impl Operation) {
        self.draw(|ui, renderer| ui.operate(renderer, &mut operation));
    }

    /// Lets `task` move the focus. What else it does is left out.
    pub fn run(&mut self, task: Task<A::Message>) {
        let Some(mut actions) = into_stream(task) else {
            return;
        };
        while let Some(action) = block_on(actions.next()) {
            if let Action::Widget(operation) = action {
                let mut next = Some(operation);
                // Moving the focus takes several passes over the widgets
                while let Some(mut operation) = next.take() {
                    self.draw(|ui, renderer| ui.operate(renderer, operation.as_mut()));
                    if let Outcome::Chain(chained) = operation.finish() {
                        next = Some(chained);
                    }
                }
            }
        }
    }

    /// Sends one event to the widgets and returns what they published and whether one of
    /// them took it, which decides what the subscriptions see.
    pub fn send(
        &mut self,
        event: Event,
        at: Point,
    ) -> (Vec<cosmic::Action<A::Message>>, event::Status) {
        self.draw(|ui, renderer| {
            let mut messages = Vec::new();
            let (_, statuses) = ui.update(
                &[event],
                mouse::Cursor::Available(at),
                renderer,
                &mut Null,
                &mut messages,
            );
            (messages, statuses[0])
        })
    }

    /// The places where the compositor delivers a drop, which every sidebar row has.
    pub fn drop_places(&mut self) -> Vec<cosmic::iced::Rectangle> {
        self.draw(|ui, renderer| {
            ui.dnd_rectangles(0, renderer)
                .into_rectangles()
                .iter()
                .map(|place| {
                    let r = &place.rectangle;
                    cosmic::iced::Rectangle::new(
                        Point::new(r.x as f32, r.y as f32),
                        Size::new(r.width as f32, r.height as f32),
                    )
                })
                .collect()
        })
    }
}

pub fn pressed(key: Key, modifiers: keyboard::Modifiers) -> Event {
    let text = match &key {
        Key::Character(text) if modifiers.is_empty() => Some(text.clone()),
        _ => None,
    };
    Event::Keyboard(keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
        location: keyboard::Location::Standard,
        modifiers,
        text,
        repeat: false,
    })
}

pub fn released(key: Key, modifiers: keyboard::Modifiers) -> Event {
    Event::Keyboard(keyboard::Event::KeyReleased {
        key: key.clone(),
        modified_key: key,
        physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
        location: keyboard::Location::Standard,
        modifiers,
    })
}

/// The next press of a key that is held down.
pub fn repeated(key: Key, modifiers: keyboard::Modifiers) -> Event {
    let mut event = pressed(key, modifiers);
    if let Event::Keyboard(keyboard::Event::KeyPressed { repeat, .. }) = &mut event {
        *repeat = true;
    }
    event
}
