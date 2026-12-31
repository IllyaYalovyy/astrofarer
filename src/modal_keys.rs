// Copyright 2026 Illya Yalovyy
// SPDX-License-Identifier: GPL-3.0-only

//! The keyboard of an open message.
//!
//! libcosmic draws a message over the window and keeps only the pointer from what is behind.
//! A sidebar entry, text field or button there keeps the focus it had and would take every
//! key that the message does not. The message is asked first, so [`ModalKeys`] stops such
//! keys there.
//!
//! A row of libcosmic's segmented button opens on the release of Enter, whether or not it
//! had the press. A message keeps the keys it took from the rows, which therefore cannot
//! tell from their events that one was shown. [`behind_message`] is told by the view.

use crate::pass_to_content::pass_to_content;
use cosmic::iced::Event;
use cosmic::iced::core::keyboard::{self, Key, Modifiers, key};
use cosmic::iced::core::widget::{Tree, tree};
use cosmic::iced::core::{Clipboard, Layout, Shell, Widget, mouse};
use cosmic::{Element, Renderer, Theme};

/// Wraps the message `content`. A key that none of its widgets takes reaches neither the
/// window behind it nor the key shortcuts, and is told to `on_key`.
pub fn modal_keys<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    on_key: fn(Modifiers, Key, key::Physical) -> Message,
) -> Element<'a, Message> {
    Element::new(ModalKeys {
        content: content.into(),
        on_key,
    })
}

struct ModalKeys<'a, Message> {
    content: Element<'a, Message>,
    on_key: fn(Modifiers, Key, key::Physical) -> Message,
}

impl<Message> Widget<Message, Theme, Renderer> for ModalKeys<'_, Message> {
    pass_to_content!(content: children, diff, size, layout, operate, mouse_interaction, draw, overlay, drag_destinations);

    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &cosmic::iced::Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        match event {
            // No widget acts on it, and the toolkit maximizes the window with it
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(key::Named::F11),
                ..
            }) => {}
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                ..
            }) => {
                shell.publish((self.on_key)(*modifiers, key.clone(), *physical_key));
                shell.capture_event();
            }
            // A release activates a sidebar entry, and input methods type without keys
            Event::Keyboard(keyboard::Event::KeyReleased { .. }) | Event::InputMethod(_) => {
                shell.capture_event();
            }
            _ => {}
        }
    }
}

/// Wraps a sidebar or tab bar, which a message is drawn over when `message_shown`. An
/// Enter opens a row of it only if it was pressed here with no message shown since.
pub fn behind_message<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    message_shown: bool,
) -> Element<'a, Message> {
    Element::new(BehindMessage {
        content: content.into(),
        message_shown,
    })
}

struct BehindMessage<'a, Message> {
    content: Element<'a, Message>,
    message_shown: bool,
}

/// Whether the Enter that is down was pressed here with no message shown since.
#[derive(Default)]
struct EnterDown(bool);

impl<Message> Widget<Message, Theme, Renderer> for BehindMessage<'_, Message> {
    pass_to_content!(content: children, size, layout, operate, mouse_interaction, draw, overlay, drag_destinations);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<EnterDown>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(EnterDown::default())
    }

    // Every view is compared with the one before it ahead of its first event
    fn diff(&mut self, tree: &mut Tree) {
        if self.message_shown {
            tree.state.downcast_mut::<EnterDown>().0 = false;
        }
        tree.diff_children(std::slice::from_mut(&mut self.content));
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &cosmic::iced::Rectangle,
    ) {
        match event {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(key::Named::Enter),
                repeat: false,
                ..
            }) => tree.state.downcast_mut::<EnterDown>().0 = true,
            Event::Keyboard(keyboard::Event::KeyReleased {
                key: Key::Named(key::Named::Enter),
                ..
            }) if !std::mem::take(&mut tree.state.downcast_mut::<EnterDown>().0) => {
                shell.capture_event();
                return;
            }
            _ => {}
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }
}
