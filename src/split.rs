//! The split view: two tabs shown side by side in one window.

use cosmic::iced::core::event::Event;
use cosmic::iced::core::mouse;
use cosmic::iced::core::renderer;
use cosmic::iced::core::widget::{Operation, Tree};
use cosmic::iced::core::{
    Clipboard, Layout, Length, Rectangle, Shell, Size, Vector, Widget, layout, overlay, touch,
};
use cosmic::widget::segmented_button::Entity;
use cosmic::{Element, Renderer, Theme};

/// The tabs of the two panes. The active tab is the focused pane; the other
/// pane keeps its own tab, so its location, selection and scroll position stay
/// as they are while the focused one is used.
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

    /// The pane showing `entity`.
    pub fn pane_of(&self, entity: Entity) -> Option<usize> {
        self.panes.iter().position(|pane| *pane == entity)
    }

    /// The tab of the pane without the focus.
    pub const fn other(&self) -> Entity {
        self.panes[1 - self.focused]
    }

    /// Follows the newly active tab: a pane's own tab focuses that pane, any
    /// other tab is shown in the focused pane instead of its tab.
    pub fn follow(&mut self, active: Entity) {
        match self.pane_of(active) {
            Some(pane) => self.focused = pane,
            None => self.panes[self.focused] = active,
        }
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
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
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

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }

    fn drag_destinations(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        dnd_rectangles: &mut cosmic::iced::core::clipboard::DndDestinationRectangles,
    ) {
        self.content.as_widget().drag_destinations(
            &tree.children[0],
            layout,
            renderer,
            dnd_rectangles,
        );
    }
}

impl<'a, Message: Clone + 'a> From<PaneFocus<'a, Message>> for Element<'a, Message> {
    fn from(pane: PaneFocus<'a, Message>) -> Self {
        Element::new(pane)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::widget::segmented_button::{Model, SingleSelect};

    fn entities() -> (Entity, Entity, Entity) {
        let mut model = Model::<SingleSelect>::default();
        (
            model.insert().id(),
            model.insert().id(),
            model.insert().id(),
        )
    }

    #[test]
    fn another_tab_replaces_only_the_focused_pane() {
        let (left, right, third) = entities();
        let mut split = Split::new(left, right);
        assert_eq!(split.other(), right);

        split.follow(right);
        assert_eq!((split.panes, split.focused), ([left, right], 1));
        assert_eq!(split.other(), left);

        split.follow(third);
        assert_eq!((split.panes, split.focused), ([left, third], 1));
        split.follow(left);
        assert_eq!((split.panes, split.focused), ([left, third], 0));
        assert_eq!(split.pane_of(right), None);
    }
}
