//! The split view: two panes shown side by side in one tab.

use crate::pass_to_content::pass_to_content;
use cosmic::iced::core::event::Event;
use cosmic::iced::core::mouse;
use cosmic::iced::core::widget::Tree;
use cosmic::iced::core::{Clipboard, Layout, Rectangle, Shell, Widget, touch};
use cosmic::widget::segmented_button::Entity;
use cosmic::{Element, Renderer, Theme};

/// The two panes of a tab. The other pane keeps its location, selection and
/// scroll position while the focused one is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Split {
    pub panes: [Entity; 2],
    pub focused: usize,
    /// Entries are marked by how they differ from the other pane's
    pub compare: bool,
}

impl Split {
    /// A split with `focused` in the first pane and `other` in the second.
    pub const fn new(focused: Entity, other: Entity) -> Self {
        Self {
            panes: [focused, other],
            focused: 0,
            compare: false,
        }
    }

    /// The side of the pane `entity`.
    pub fn pane_of(&self, entity: Entity) -> Option<usize> {
        self.panes.iter().position(|pane| *pane == entity)
    }

    /// The pane without the focus.
    pub const fn other(&self) -> Entity {
        self.panes[1 - self.focused]
    }

    /// Swaps the sides. The focus moves with its pane.
    pub fn swap(&mut self) {
        self.panes.swap(0, 1);
        self.focused = 1 - self.focused;
    }
}

/// Sends a message when a mouse button or finger is pressed on its content,
/// before the content handles the press, without taking the press from it.
pub struct PaneFocus<'a, Message> {
    content: Element<'a, Message>,
    on_press: Option<Message>,
}

impl<'a, Message> PaneFocus<'a, Message> {
    pub fn new(content: impl Into<Element<'a, Message>>, on_press: Option<Message>) -> Self {
        Self {
            content: content.into(),
            on_press,
        }
    }
}

impl<Message: Clone> Widget<Message, Theme, Renderer> for PaneFocus<'_, Message> {
    pass_to_content!(content: children, diff, size, layout, operate, mouse_interaction, draw, overlay, drag_destinations);

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let pressed = matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(_))
                | Event::Touch(touch::Event::FingerPressed { .. })
        );
        if pressed
            && cursor.is_over(layout.bounds())
            && let Some(message) = &self.on_press
        {
            shell.publish(message.clone());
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

impl<'a, Message: Clone + 'a> From<PaneFocus<'a, Message>> for Element<'a, Message> {
    fn from(pane: PaneFocus<'a, Message>) -> Self {
        Element::new(pane)
    }
}
