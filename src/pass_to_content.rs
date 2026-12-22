//! For widgets that wrap one element: the methods of `Widget` they leave to it.

/// Implements the named methods of `Widget` by passing each call on to the element in the
/// field `$content`, whose state is the first child of the wrapper's.
macro_rules! pass_to_content {
    ($content:ident: $($method:ident),+ $(,)?) => {
        $( $crate::pass_to_content::pass_to_content!(@$method $content); )+
    };
    (@children $content:ident) => {
        fn children(&self) -> Vec<cosmic::iced::core::widget::Tree> {
            vec![cosmic::iced::core::widget::Tree::new(&self.$content)]
        }
    };
    (@diff $content:ident) => {
        fn diff(&mut self, tree: &mut cosmic::iced::core::widget::Tree) {
            tree.diff_children(std::slice::from_mut(&mut self.$content));
        }
    };
    (@size $content:ident) => {
        fn size(&self) -> cosmic::iced::Size<cosmic::iced::Length> {
            self.$content.as_widget().size()
        }
    };
    (@layout $content:ident) => {
        fn layout(
            &mut self,
            tree: &mut cosmic::iced::core::widget::Tree,
            renderer: &cosmic::Renderer,
            limits: &cosmic::iced::core::layout::Limits,
        ) -> cosmic::iced::core::layout::Node {
            self.$content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, limits)
        }
    };
    (@operate $content:ident) => {
        fn operate(
            &mut self,
            tree: &mut cosmic::iced::core::widget::Tree,
            layout: cosmic::iced::core::Layout<'_>,
            renderer: &cosmic::Renderer,
            operation: &mut dyn cosmic::iced::core::widget::Operation,
        ) {
            self.$content
                .as_widget_mut()
                .operate(&mut tree.children[0], layout, renderer, operation);
        }
    };
    (@mouse_interaction $content:ident) => {
        fn mouse_interaction(
            &self,
            tree: &cosmic::iced::core::widget::Tree,
            layout: cosmic::iced::core::Layout<'_>,
            cursor: cosmic::iced::core::mouse::Cursor,
            viewport: &cosmic::iced::Rectangle,
            renderer: &cosmic::Renderer,
        ) -> cosmic::iced::core::mouse::Interaction {
            self.$content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            )
        }
    };
    (@draw $content:ident) => {
        fn draw(
            &self,
            tree: &cosmic::iced::core::widget::Tree,
            renderer: &mut cosmic::Renderer,
            theme: &cosmic::Theme,
            style: &cosmic::iced::core::renderer::Style,
            layout: cosmic::iced::core::Layout<'_>,
            cursor: cosmic::iced::core::mouse::Cursor,
            viewport: &cosmic::iced::Rectangle,
        ) {
            self.$content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
            );
        }
    };
    (@overlay $content:ident) => {
        fn overlay<'b>(
            &'b mut self,
            tree: &'b mut cosmic::iced::core::widget::Tree,
            layout: cosmic::iced::core::Layout<'b>,
            renderer: &cosmic::Renderer,
            viewport: &cosmic::iced::Rectangle,
            translation: cosmic::iced::Vector,
        ) -> Option<cosmic::iced::core::overlay::Element<'b, Message, cosmic::Theme, cosmic::Renderer>>
        {
            self.$content.as_widget_mut().overlay(
                &mut tree.children[0],
                layout,
                renderer,
                viewport,
                translation,
            )
        }
    };
    (@drag_destinations $content:ident) => {
        fn drag_destinations(
            &self,
            tree: &cosmic::iced::core::widget::Tree,
            layout: cosmic::iced::core::Layout<'_>,
            renderer: &cosmic::Renderer,
            dnd_rectangles: &mut cosmic::iced::core::clipboard::DndDestinationRectangles,
        ) {
            self.$content.as_widget().drag_destinations(
                &tree.children[0],
                layout,
                renderer,
                dnd_rectangles,
            );
        }
    };
}

pub(crate) use pass_to_content;
