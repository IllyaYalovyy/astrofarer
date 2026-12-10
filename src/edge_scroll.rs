//! Scrolls the items of a tab while files dragged over them rest near their top or
//! bottom edge, and keeps drops on what is shown.

use cosmic::iced::clipboard::dnd::{
    DndAction, DndDestinationRectangle, DndEvent, DndSurface, OfferEvent,
};
use cosmic::iced::core::clipboard::DndDestinationRectangles;
use cosmic::iced::core::event::Event;
use cosmic::iced::core::mouse;
use cosmic::iced::core::renderer;
use cosmic::iced::core::widget::{Operation, Tree, tree};
use cosmic::iced::core::{
    Clipboard, Layout, Length, Point, Rectangle, Shell, Size, Vector, Widget, layout, overlay,
};
use cosmic::{Element, Renderer, Theme};
use std::borrow::Cow;

/// How far from the top or bottom edge a drag scrolls, at most a quarter of the height.
pub const EDGE: f32 = 48.0;
/// The scroll per tick of the auto-scroll timer at the very edge.
pub const MAX_SPEED: f32 = 8.0;
/// The scroll per tick on entering the edge.
const MIN_SPEED: f32 = 1.0;

/// How far to scroll per tick for a drag at `position` over `bounds`: upwards
/// (negative) near the top, downwards near the bottom, faster closer to the edge.
pub fn edge_speed(bounds: Rectangle, position: Point) -> Option<f32> {
    if !bounds.contains(position) {
        return None;
    }
    let edge = EDGE.min(bounds.height / 4.0);
    let speed = |distance: f32| (MAX_SPEED * (1.0 - distance / edge)).max(MIN_SPEED);
    let (top, bottom) = (position.y - bounds.y, bounds.y + bounds.height - position.y);
    if top < edge {
        Some(-speed(top))
    } else if bottom < edge {
        Some(speed(bottom))
    } else {
        None
    }
}

/// Reports with `on_scroll` how fast to scroll while dragged files accepted by
/// `mime_types` are near an edge of its content, and `None` once they are not.
/// Drops only reach the visible part of the content's destinations, so a folder
/// scrolled partly out of view does not take drops meant for what covers it.
///
/// The compositor picks the destination under the files only when they enter or
/// move, so once the content scrolls under files held still it would deliver the drop
/// to the folder that was there before. The content's destinations must cover all of
/// it: the files then leave that folder and enter the one now under them, which gets
/// the drop.
pub struct EdgeScroll<'a, Message> {
    content: Element<'a, Message>,
    on_scroll: Box<dyn Fn(Option<f32>) -> Message + 'a>,
    mime_types: Cow<'static, [String]>,
}

impl<'a, Message> EdgeScroll<'a, Message> {
    pub fn new(
        content: impl Into<Element<'a, Message>>,
        mime_types: Cow<'static, [String]>,
        on_scroll: impl Fn(Option<f32>) -> Message + 'a,
    ) -> Self {
        Self {
            content: content.into(),
            on_scroll: Box::new(on_scroll),
            mime_types,
        }
    }
}

#[derive(Default)]
struct State {
    /// The drag carries data the content accepts.
    accepted: bool,
    /// The speed last reported.
    speed: Option<f32>,
    /// Files over one of the content's destinations.
    over: Option<Over>,
    /// The action chosen for the drag.
    action: Option<DndAction>,
    /// The window the files are dragged over, for entering another destination.
    surface: Option<DndSurface>,
}

/// Where files are over the content, the destination the compositor delivers them to,
/// and the one under them now.
#[derive(Clone, Copy)]
struct Over {
    x: f64,
    y: f64,
    reported: u128,
    target: u128,
    dropped: bool,
}

impl<Message> EdgeScroll<'_, Message> {
    /// The parts of the content's destinations that are shown, outermost first.
    fn visible_destinations(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
    ) -> Vec<DndDestinationRectangle> {
        let mut inner = DndDestinationRectangles::new();
        self.content
            .as_widget()
            .drag_destinations(tree, layout, renderer, &mut inner);
        // A scrollable registers its items whole, even where they are scrolled out of view
        let bounds = layout.bounds();
        let (left, top) = (f64::from(bounds.x), f64::from(bounds.y));
        let (right, bottom) = (
            left + f64::from(bounds.width),
            top + f64::from(bounds.height),
        );
        inner
            .as_ref()
            .iter()
            .filter_map(|destination| {
                let r = &destination.rectangle;
                let (x, y) = (r.x.max(left), r.y.max(top));
                let (width, height) = (
                    (r.x + r.width).min(right) - x,
                    (r.y + r.height).min(bottom) - y,
                );
                (width > 0.0 && height > 0.0).then(|| {
                    let mut destination = destination.clone();
                    destination.rectangle.x = x;
                    destination.rectangle.y = y;
                    destination.rectangle.width = width;
                    destination.rectangle.height = height;
                    destination
                })
            })
            .collect()
    }
}

/// The innermost of `destinations` (outermost first) at `x`, `y` accepting one of `mime_types`.
fn destination_at<'d>(
    destinations: &'d [DndDestinationRectangle],
    x: f64,
    y: f64,
    mime_types: &[String],
) -> Option<&'d DndDestinationRectangle> {
    destinations.iter().rev().find(|d| {
        let r = &d.rectangle;
        (r.x..r.x + r.width).contains(&x)
            && (r.y..r.y + r.height).contains(&y)
            && d.mime_types
                .iter()
                .any(|m| mime_types.iter().any(|t| t == m))
    })
}

impl<Message> Widget<Message, Theme, Renderer> for EdgeScroll<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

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
        let state = tree.state.downcast_mut::<State>();
        if let Event::Dnd(DndEvent::Offer(id, offer)) = event {
            match offer {
                OfferEvent::Enter { x, y, .. } | OfferEvent::Motion { x, y } => {
                    // The compositor has just picked the destination under the files
                    if let OfferEvent::Enter { surface, .. } = offer {
                        state.surface = Some(surface.clone());
                    }
                    let destinations =
                        self.visible_destinations(&tree.children[0], layout, renderer);
                    state.over = id
                        .filter(|id| destinations.iter().any(|d| d.id == *id))
                        .map(|id| Over {
                            x: *x,
                            y: *y,
                            reported: id,
                            target: id,
                            dropped: false,
                        });
                }
                OfferEvent::SelectedAction(action) => state.action = Some(*action),
                OfferEvent::Leave => {
                    state.over = None;
                    state.action = None;
                    state.surface = None;
                }
                _ => {}
            }
        }

        // The content moved under files held still: they leave what was under them and
        // enter what is now.
        let mut moved = Vec::new();
        if let Some(over) = state.over.as_mut().filter(|over| !over.dropped)
            && let Some(surface) = &state.surface
        {
            let destinations = self.visible_destinations(&tree.children[0], layout, renderer);
            if let Some(under) = destination_at(&destinations, over.x, over.y, &self.mime_types)
                && under.id != over.target
            {
                let (left, entered) = (over.target, under.id);
                over.target = entered;
                moved.push(DndEvent::Offer(Some(left), OfferEvent::LeaveDestination));
                moved.push(DndEvent::Offer(
                    Some(entered),
                    OfferEvent::Enter {
                        x: over.x,
                        y: over.y,
                        mime_types: under.mime_types.iter().map(ToString::to_string).collect(),
                        surface: surface.clone(),
                    },
                ));
                if let Some(action) = state.action {
                    moved.push(DndEvent::Offer(
                        Some(entered),
                        OfferEvent::SelectedAction(action),
                    ));
                }
            }
        }
        for moved in &moved {
            // Each in a fresh shell: a destination ignores an event once one is captured
            let mut messages = Vec::new();
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                &Event::Dnd(moved.clone()),
                layout,
                cursor,
                renderer,
                clipboard,
                &mut Shell::new(&mut messages),
                viewport,
            );
            for message in messages {
                shell.publish(message);
            }
        }
        if !moved.is_empty() {
            shell.request_redraw();
        }

        // What the compositor still delivers to the destination it picked goes to the one
        // under the files
        let state = tree.state.downcast_mut::<State>();
        let mut redirected = None;
        if let Event::Dnd(DndEvent::Offer(id, offer)) = event
            && let Some(over) = state.over.as_mut()
            && *id == Some(over.reported)
            && matches!(
                offer,
                OfferEvent::Drop | OfferEvent::Data { .. } | OfferEvent::SelectedAction(_)
            )
        {
            over.dropped |= matches!(offer, OfferEvent::Drop);
            if over.target != over.reported {
                redirected = Some(Event::Dnd(DndEvent::Offer(
                    Some(over.target),
                    offer.clone(),
                )));
            }
        }
        let event = redirected.as_ref().unwrap_or(event);

        // Offers carry window coordinates whichever destination they are for, and
        // arrive before the destinations below take them.
        if let Event::Dnd(DndEvent::Offer(_, offer)) = event {
            let at = |x: f64, y: f64| {
                #[allow(clippy::cast_possible_truncation)]
                let position = Point::new(x as f32, y as f32);
                edge_speed(layout.bounds(), position)
            };
            let speed = match offer {
                OfferEvent::Enter {
                    x, y, mime_types, ..
                } => {
                    // The window reports entering without types, then each destination with its own
                    if !mime_types.is_empty() {
                        state.accepted = mime_types.iter().any(|m| self.mime_types.contains(m));
                    }
                    if state.accepted { at(*x, *y) } else { None }
                }
                OfferEvent::Motion { x, y } if state.accepted => at(*x, *y),
                OfferEvent::Leave | OfferEvent::Drop => {
                    state.accepted = false;
                    None
                }
                OfferEvent::Motion { .. } => None,
                // Entering the next destination or the motion that follows decides
                _ => state.speed,
            };
            if speed != state.speed {
                state.speed = speed;
                shell.publish((self.on_scroll)(speed));
            }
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
        dnd_rectangles: &mut DndDestinationRectangles,
    ) {
        for destination in self.visible_destinations(&tree.children[0], layout, renderer) {
            dnd_rectangles.push(destination);
        }
    }
}

impl<'a, Message: 'a> From<EdgeScroll<'a, Message>> for Element<'a, Message> {
    fn from(edge_scroll: EdgeScroll<'a, Message>) -> Self {
        Element::new(edge_scroll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_faster_closer_to_an_edge_and_not_in_the_middle_or_outside() {
        let bounds = Rectangle::new(Point::new(10.0, 100.0), Size::new(300.0, 400.0));
        let at = |y: f32| edge_speed(bounds, Point::new(50.0, y));
        assert_eq!(at(100.0), Some(-MAX_SPEED));
        assert!(at(120.0).unwrap() > -MAX_SPEED && at(120.0).unwrap() < 0.0);
        assert_eq!(at(100.0 + EDGE - 0.5), Some(-MIN_SPEED));
        assert_eq!(at(100.0 + EDGE), None);
        assert_eq!(at(300.0), None);
        assert_eq!(at(500.0 - EDGE + 0.5), Some(MIN_SPEED));
        assert!(at(499.0).unwrap() > at(480.0).unwrap());
        // Above, below or beside the items, over other drop targets
        assert_eq!(at(99.0), None);
        assert_eq!(at(501.0), None);
        assert_eq!(edge_speed(bounds, Point::new(5.0, 101.0)), None);
        // A short area keeps a middle that does not scroll
        let short = Rectangle::new(Point::ORIGIN, Size::new(100.0, 80.0));
        assert_eq!(edge_speed(short, Point::new(50.0, 20.0)), None);
        assert!(edge_speed(short, Point::new(50.0, 19.0)).is_some());
    }
}
