// Copyright 2026 Illya Yalovyy
// SPDX-License-Identifier: GPL-3.0-only

//! Reordering the favorites in the sidebar.
//!
//! A favorite is dragged with the pointer inside the sidebar; this never becomes a
//! drag-and-drop offer, so files dropped on the sidebar are told apart by construction.
//! libcosmic's segmented button can only reorder all of its items, so [`FavoriteRows`]
//! wraps it and limits the drag to the favorite rows.

use cosmic::iced::clipboard::dnd::{
    DndDestinationRectangle, DndEvent, DndSurface, OfferEvent, SourceEvent,
};
use cosmic::iced::core::clipboard::DndDestinationRectangles;
use cosmic::iced::core::keyboard::{self, Key, Location, Modifiers, key};
use cosmic::iced::core::widget::{Operation, Tree, tree};
use cosmic::iced::core::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, mouse, overlay, renderer,
};
use cosmic::iced::{Border, Event, Length, Point, Rectangle, Size, Vector};
use cosmic::widget::segmented_button::Entity;
use cosmic::{Element, Renderer, Theme};

use crate::config::Favorite;

/// Pointer travel before pressing a favorite turns into dragging it.
const DRAG_THRESHOLD: f32 = 10.0;
/// How far into a row, from its top or bottom, a file drag counts as being between favorites.
const BETWEEN_EDGE: f32 = 6.0;
const INDICATOR_THICKNESS: f32 = 4.0;

/// A requested change of a favorite's place, in terms of the favorite rows of the sidebar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FavoriteMove {
    Up,
    Down,
    /// Insert before this favorite row; the number of rows means after the last one.
    ToRow(usize),
}

/// Index in the favorites for inserting before row `row_slot`, where `shown` holds the index
/// of every favorite that has a sidebar row. Favorites without a row are never counted.
pub fn insert_index(shown: &[usize], row_slot: usize) -> Option<usize> {
    if row_slot == shown.len() {
        shown.last().map(|last| last + 1)
    } else {
        shown.get(row_slot).copied()
    }
}

/// Where the favorite at `index` ends up when the one at `from` moves to `to`.
pub fn index_after_move(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

/// The one way favorites are reordered: apply `change` to the favorite shown in row `row`.
///
/// Returns the reordered favorites with the old and new index of the moved one, or `None`
/// if the move is not possible or would change nothing.
pub fn move_favorite(
    favorites: &[Favorite],
    shown: &[usize],
    row: usize,
    change: FavoriteMove,
) -> Option<(Vec<Favorite>, usize, usize)> {
    let from = *shown.get(row)?;
    let row_slot = match change {
        FavoriteMove::Up => row.checked_sub(1)?,
        // Past the next row
        FavoriteMove::Down => row + 2,
        FavoriteMove::ToRow(row_slot) => row_slot,
    };
    // Counted before the favorite is taken out
    let slot = insert_index(shown, row_slot)?;
    let to = if slot > from { slot - 1 } else { slot };
    if to == from || from >= favorites.len() || to >= favorites.len() {
        return None;
    }
    let mut favorites = favorites.to_vec();
    let favorite = favorites.remove(from);
    favorites.insert(to, favorite);
    Some((favorites, from, to))
}

/// The favorite rows form one block: `rows` are their bounds from top to bottom.
fn in_section(rows: &[Rectangle], point: Point) -> bool {
    rows.first().zip(rows.last()).is_some_and(|(first, last)| {
        point.x >= first.x
            && point.x < first.x + first.width
            && point.y >= first.y
            && point.y < last.y + last.height
    })
}

/// Row slot for a dragged favorite, or `None` outside the favorites.
fn reorder_slot(rows: &[Rectangle], point: Point) -> Option<usize> {
    in_section(rows, point).then(|| rows.iter().filter(|row| row.center_y() < point.y).count())
}

/// Height of the boundary before row `slot`.
fn boundary(rows: &[Rectangle], slot: usize) -> f32 {
    match (
        slot.checked_sub(1).and_then(|i| rows.get(i)),
        rows.get(slot),
    ) {
        (Some(above), Some(below)) => f32::midpoint(above.y + above.height, below.y),
        (None, Some(below)) => below.y,
        (Some(above), None) => above.y + above.height,
        (None, None) => 0.0,
    }
}

/// Row slot for a file drag that is between favorites, or `None` while it is over a row
/// (where a drop copies or moves into it) or outside the favorites.
fn between_slot(rows: &[Rectangle], point: Point) -> Option<usize> {
    if !in_section(rows, point) {
        return None;
    }
    (0..=rows.len()).find(|&slot| {
        let above = slot.checked_sub(1).and_then(|i| rows.get(i));
        let gap = above
            .zip(rows.get(slot))
            .map_or(0.0, |(above, below)| below.y - above.y - above.height);
        (point.y - boundary(rows, slot)).abs() <= gap / 2.0 + BETWEEN_EDGE
    })
}

#[derive(Debug)]
struct Pointer {
    entity: Entity,
    /// The favorites when the button was pressed; a drag is dropped if they change.
    favorites: Vec<(Entity, Favorite)>,
    origin: Point,
    dragging: bool,
    slot: Option<usize>,
}

#[derive(Debug, Default)]
struct State {
    pointer: Option<Pointer>,
    offer: FileOffer,
}

/// A file drag over the sidebar.
#[derive(Debug, Default)]
struct FileOffer {
    /// Row slot while the drag is between favorites.
    slot: Option<usize>,
    dropped: bool,
    /// Last enter event and action, to repeat when the drag returns to a row.
    entered: Option<OfferEvent<DndSurface>>,
    action: Option<OfferEvent<DndSurface>>,
    /// The sidebar was told the drag left, because it is in a gap between favorites.
    in_gap: bool,
}

impl FileOffer {
    /// The drag went away without dropping.
    fn leave(&mut self) {
        self.slot = None;
        self.in_gap = false;
        self.action = None;
    }

    /// The last enter event, repeated at another place.
    fn entered_at(&self, new_x: f64, new_y: f64) -> Option<OfferEvent<DndSurface>> {
        let mut event = self.entered.clone()?;
        if let OfferEvent::Enter { x, y, .. } = &mut event {
            (*x, *y) = (new_x, new_y);
        }
        Some(event)
    }

    /// What makes the sidebar forget a drop which this wrapper took. libcosmic keeps a
    /// dropped offer, and highlights its item, until the data arrives. Entering again,
    /// outside every item, replaces it with one which leaving discards.
    fn withdraw(&self) -> Vec<OfferEvent<DndSurface>> {
        self.entered_at(-1.0, -1.0)
            .into_iter()
            .chain([OfferEvent::LeaveDestination])
            .collect()
    }

    /// Follows `offer` and returns what the sidebar is to be told. The gaps between
    /// favorites are drop destinations only for this wrapper: the sidebar sees the drag
    /// leave there and come back, as it would if they were not destinations at all.
    fn track(
        &mut self,
        offer: &OfferEvent<DndSurface>,
        rows: &[Rectangle],
    ) -> Vec<OfferEvent<DndSurface>> {
        let is_gap = |x: &f64, y: &f64| {
            let point = Point::new(*x as f32, *y as f32);
            in_section(rows, point) && !rows.iter().any(|row| row.contains(point))
        };
        match offer {
            OfferEvent::Enter { x, y, .. } => {
                self.slot = between_slot(rows, Point::new(*x as f32, *y as f32));
                self.dropped = false;
                self.entered = Some(offer.clone());
                self.in_gap = is_gap(x, y);
                if self.in_gap {
                    return Vec::new();
                }
            }
            OfferEvent::Motion { x, y } => {
                self.slot = between_slot(rows, Point::new(*x as f32, *y as f32));
                let was_in_gap = std::mem::replace(&mut self.in_gap, is_gap(x, y));
                match (was_in_gap, self.in_gap) {
                    (false, true) => return vec![OfferEvent::LeaveDestination],
                    (true, true) => return Vec::new(),
                    (true, false) => {
                        return self
                            .entered_at(*x, *y)
                            .into_iter()
                            .chain(self.action.clone())
                            .chain([offer.clone()])
                            .collect();
                    }
                    (false, false) => {}
                }
            }
            OfferEvent::SelectedAction(_) => self.action = Some(offer.clone()),
            OfferEvent::Drop => self.dropped = true,
            // The data of a dropped offer still arrives after leaving
            OfferEvent::Leave | OfferEvent::LeaveDestination if !self.dropped => self.leave(),
            _ => {}
        }
        vec![offer.clone()]
    }
}

/// A favorite row of the wrapped sidebar.
#[derive(Clone, Debug)]
pub struct FavoriteRow {
    /// Position among all items of the sidebar.
    pub position: usize,
    pub entity: Entity,
    pub favorite: Favorite,
}

/// Wraps the sidebar's vertical segmented button to reorder its favorite rows.
pub struct FavoriteRows<'a, Message> {
    pub content: Element<'a, Message>,
    /// Drag and drop destination id of `content`.
    pub drag_id: u128,
    /// Favorite rows from top to bottom.
    pub rows: Vec<FavoriteRow>,
    /// A favorite was dragged or moved with the keyboard.
    pub on_move: fn(Entity, FavoriteMove) -> Message,
    /// Offered the data and mime type of a drop between favorites, with the row slot. A
    /// message takes the drop; `None` leaves it to `content`.
    pub on_drop_between: fn(usize, &[u8], &str) -> Option<Message>,
    /// The item a message of `content` activates, used to ask it which item has the focus.
    pub activated: fn(&Message) -> Option<Entity>,
}

impl<Message> FavoriteRows<'_, Message> {
    /// The drop destinations `content` registers for the favorite rows.
    fn row_destinations(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
    ) -> Vec<DndDestinationRectangle> {
        // The segmented button registers one drop rectangle per item, in order
        let mut rectangles = DndDestinationRectangles::new();
        self.content.as_widget().drag_destinations(
            &tree.children[0],
            layout,
            renderer,
            &mut rectangles,
        );
        let mut rectangles = rectangles.into_rectangles();
        rectangles.reverse();
        self.rows
            .iter()
            .filter_map(|row| rectangles.get(row.position).cloned())
            .collect()
    }

    fn row_bounds(&self, tree: &Tree, layout: Layout<'_>, renderer: &Renderer) -> Vec<Rectangle> {
        self.row_destinations(tree, layout, renderer)
            .into_iter()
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

    fn favorites(&self) -> Vec<(Entity, Favorite)> {
        self.rows
            .iter()
            .map(|row| (row.entity, row.favorite.clone()))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn update_content(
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

    /// The focused item, found by asking `content` what Enter would activate.
    fn focused(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        viewport: &Rectangle,
    ) -> Option<Entity> {
        let enter = Event::Keyboard(keyboard::Event::KeyReleased {
            key: Key::Named(key::Named::Enter),
            modified_key: Key::Named(key::Named::Enter),
            physical_key: key::Physical::Code(key::Code::Enter),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
        });
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        self.update_content(
            tree,
            &enter,
            layout,
            mouse::Cursor::Unavailable,
            renderer,
            clipboard,
            &mut shell,
            viewport,
        );
        messages.iter().find_map(self.activated)
    }
}

impl<Message> Widget<Message, Theme, Renderer> for FavoriteRows<'_, Message> {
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
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let bounds = self.row_bounds(tree, layout, renderer);
                let pointer = cursor.position().and_then(|origin| {
                    let row = bounds.iter().position(|row| row.contains(origin))?;
                    Some(Pointer {
                        entity: self.rows.get(row)?.entity,
                        favorites: self.favorites(),
                        origin,
                        dragging: false,
                        slot: None,
                    })
                });
                tree.state.downcast_mut::<State>().pointer = pointer;
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let bounds = self.row_bounds(tree, layout, renderer);
                let state = tree.state.downcast_mut::<State>();
                if let Some(pointer) = &mut state.pointer {
                    let position = cursor.position();
                    let started = !pointer.dragging
                        && position.is_some_and(|p| p.distance(pointer.origin) >= DRAG_THRESHOLD);
                    pointer.dragging |= started;
                    if pointer.dragging {
                        pointer.slot = position.and_then(|p| reorder_slot(&bounds, p));
                        if started {
                            // Make the sidebar forget the press, so that releasing the
                            // button does not also open the dragged favorite
                            for event in [
                                mouse::Event::ButtonPressed(mouse::Button::Left),
                                mouse::Event::ButtonReleased(mouse::Button::Left),
                            ] {
                                self.update_content(
                                    tree,
                                    &Event::Mouse(event),
                                    layout,
                                    mouse::Cursor::Unavailable,
                                    renderer,
                                    clipboard,
                                    shell,
                                    viewport,
                                );
                            }
                        }
                        self.update_content(
                            tree,
                            event,
                            layout,
                            mouse::Cursor::Unavailable,
                            renderer,
                            clipboard,
                            shell,
                            viewport,
                        );
                        shell.capture_event();
                        shell.request_redraw();
                        return;
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let state = tree.state.downcast_mut::<State>();
                if let Some(pointer) = state.pointer.take()
                    && pointer.dragging
                {
                    // The cursor may have moved since the last motion event
                    let bounds = self.row_bounds(tree, layout, renderer);
                    if let Some(slot) = cursor.position().and_then(|p| reorder_slot(&bounds, p))
                        && pointer.favorites == self.favorites()
                    {
                        shell.publish((self.on_move)(pointer.entity, FavoriteMove::ToRow(slot)));
                    }
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(named),
                modifiers,
                ..
            }) => {
                let state = tree.state.downcast_mut::<State>();
                if *named == key::Named::Escape
                    && state.pointer.as_ref().is_some_and(|p| p.dragging)
                {
                    state.pointer = None;
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                let change = match named {
                    key::Named::ArrowUp => Some(FavoriteMove::Up),
                    key::Named::ArrowDown => Some(FavoriteMove::Down),
                    _ => None,
                };
                if let Some(change) = change
                    && *modifiers == Modifiers::CTRL | Modifiers::SHIFT
                    && let Some(focused) = self.focused(tree, layout, renderer, clipboard, viewport)
                    && self.rows.iter().any(|row| row.entity == focused)
                {
                    shell.publish((self.on_move)(focused, change));
                    shell.capture_event();
                    return;
                }
            }
            Event::Dnd(DndEvent::Offer(id, offer)) if *id == Some(self.drag_id) => {
                let bounds = self.row_bounds(tree, layout, renderer);
                let state = &mut tree.state.downcast_mut::<State>().offer;
                let previous = state.slot;
                let mut forward = state.track(offer, &bounds);
                let mut taken = None;
                if let OfferEvent::Data { data, mime_type } = offer
                    && let Some(slot) = state.slot.take()
                    && state.dropped
                {
                    taken = (self.on_drop_between)(slot, data, mime_type);
                    if taken.is_some() {
                        forward = state.withdraw();
                    }
                }
                if state.slot != previous {
                    shell.request_redraw();
                }
                for offer in forward {
                    self.update_content(
                        tree,
                        &Event::Dnd(DndEvent::Offer(*id, offer)),
                        layout,
                        cursor,
                        renderer,
                        clipboard,
                        shell,
                        viewport,
                    );
                }
                if let Some(message) = taken {
                    shell.publish(message);
                    shell.capture_event();
                    shell.request_redraw();
                }
                return;
            }
            // Leaving the window names no destination
            Event::Dnd(DndEvent::Offer(None, OfferEvent::Leave)) => {
                let offer = &mut tree.state.downcast_mut::<State>().offer;
                if !offer.dropped && offer.slot.is_some() {
                    offer.leave();
                    shell.request_redraw();
                }
            }
            Event::Dnd(DndEvent::Source(SourceEvent::Finished | SourceEvent::Cancelled)) => {
                tree.state.downcast_mut::<State>().offer.slot = None;
            }
            _ => {}
        }

        self.update_content(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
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
        match &tree.state.downcast_ref::<State>().pointer {
            Some(pointer) if pointer.dragging => {
                if pointer.slot.is_some() {
                    mouse::Interaction::Grabbing
                } else {
                    mouse::Interaction::NotAllowed
                }
            }
            _ => self.content.as_widget().mouse_interaction(
                &tree.children[0],
                layout,
                cursor,
                viewport,
                renderer,
            ),
        }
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

        let state = tree.state.downcast_ref::<State>();
        let slot = match &state.pointer {
            Some(pointer) if pointer.dragging => pointer.slot,
            _ => state.offer.slot,
        };
        let Some(slot) = slot else {
            return;
        };
        let rows = self.row_bounds(tree, layout, renderer);
        let Some(first) = rows.first() else {
            return;
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: first.x,
                    y: boundary(&rows, slot) - INDICATOR_THICKNESS / 2.0,
                    width: first.width,
                    height: INDICATOR_THICKNESS,
                },
                border: Border {
                    radius: (INDICATOR_THICKNESS / 2.0).into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            cosmic::iced::Color::from(theme.cosmic().accent_color()),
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
        rectangles: &mut DndDestinationRectangles,
    ) {
        self.content
            .as_widget()
            .drag_destinations(&tree.children[0], layout, renderer, rectangles);

        // Drops are only delivered inside a destination, so cover the gaps between favorites
        let rows = self.row_destinations(tree, layout, renderer);
        if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
            let mut section = first.clone();
            section.rectangle.height = last.rectangle.y + last.rectangle.height - first.rectangle.y;
            rectangles.push(section);
        }
    }
}

impl<'a, Message: 'a> From<FavoriteRows<'a, Message>> for Element<'a, Message> {
    fn from(widget: FavoriteRows<'a, Message>) -> Self {
        Element::new(widget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn favorites(names: &str) -> Vec<Favorite> {
        names
            .chars()
            .map(|c| Favorite::Path(PathBuf::from(format!("/{c}"))))
            .collect()
    }

    fn moved(names: &str, shown: &[usize], row: usize, change: FavoriteMove) -> Option<String> {
        let (favorites, _, _) = move_favorite(&favorites(names), shown, row, change)?;
        Some(
            favorites
                .iter()
                .map(|f| f.display_name().unwrap())
                .collect(),
        )
    }

    #[test]
    fn move_favorite_to_each_slot() {
        let all = [0, 1, 2, 3];
        for (row, slot, expected) in [
            (0, 2, Some("bacd")),
            (0, 4, Some("bcda")),
            (3, 0, Some("dabc")),
            (2, 1, Some("acbd")),
            // Either side of itself changes nothing
            (1, 1, None),
            (1, 2, None),
            // Slots and rows that do not exist
            (1, 5, None),
            (4, 0, None),
        ] {
            assert_eq!(
                moved("abcd", &all, row, FavoriteMove::ToRow(slot)).as_deref(),
                expected,
                "row {row} to slot {slot}"
            );
        }
    }

    #[test]
    fn move_up_and_down_stop_at_the_ends() {
        let all = [0, 1, 2];
        assert_eq!(moved("abc", &all, 1, FavoriteMove::Up).unwrap(), "bac");
        assert_eq!(moved("abc", &all, 1, FavoriteMove::Down).unwrap(), "acb");
        assert_eq!(moved("abc", &all, 0, FavoriteMove::Up), None);
        assert_eq!(moved("abc", &all, 2, FavoriteMove::Down), None);
        assert_eq!(moved("a", &[0], 0, FavoriteMove::Up), None);
        assert_eq!(moved("a", &[0], 0, FavoriteMove::Down), None);
    }

    #[test]
    fn favorites_without_a_row_are_kept() {
        // "x" and "y" have no sidebar row
        let shown = [0, 2, 4];
        assert_eq!(
            moved("axbyc", &shown, 0, FavoriteMove::Down).unwrap(),
            "xbyac"
        );
        assert_eq!(
            moved("axbyc", &shown, 2, FavoriteMove::Up).unwrap(),
            "axcby"
        );
        assert_eq!(
            moved("axbyc", &shown, 0, FavoriteMove::ToRow(3)).unwrap(),
            "xbyca"
        );
    }

    #[test]
    fn indices_follow_a_move() {
        let after =
            |from, to| -> Vec<usize> { (0..4).map(|i| index_after_move(i, from, to)).collect() };
        assert_eq!(after(0, 2), [2, 0, 1, 3]);
        assert_eq!(after(3, 1), [0, 2, 3, 1]);
        assert_eq!(after(2, 2), [0, 1, 2, 3]);
    }

    /// Three 32 px rows, 4 px apart, starting at y = 40 below another item.
    fn rows() -> Vec<Rectangle> {
        (0..3)
            .map(|i| Rectangle {
                x: 0.0,
                y: 40.0 + 36.0 * i as f32,
                width: 200.0,
                height: 32.0,
            })
            .collect()
    }

    #[test]
    fn a_dragged_favorite_has_no_slot_outside_the_favorites() {
        let at = |x, y| reorder_slot(&rows(), Point::new(x, y));
        assert_eq!(at(10.0, 41.0), Some(0));
        assert_eq!(at(10.0, 70.0), Some(1));
        assert_eq!(at(10.0, 110.0), Some(2));
        assert_eq!(at(10.0, 143.0), Some(3));
        // Above, below and beside the section
        assert_eq!(at(10.0, 39.0), None);
        assert_eq!(at(10.0, 145.0), None);
        assert_eq!(at(250.0, 70.0), None);
        assert_eq!(reorder_slot(&[], Point::new(10.0, 10.0)), None);
    }

    #[test]
    fn a_file_drag_is_between_favorites_only_near_a_boundary() {
        let at = |y| between_slot(&rows(), Point::new(10.0, y));
        // Near the top, between rows and near the bottom
        assert_eq!(at(42.0), Some(0));
        assert_eq!(at(70.0), Some(1));
        assert_eq!(at(74.0), Some(1));
        assert_eq!(at(80.0), Some(1));
        assert_eq!(at(142.0), Some(3));
        // On a row, where a drop goes into it
        assert_eq!(at(56.0), None);
        assert_eq!(at(92.0), None);
        // Outside the favorites
        assert_eq!(at(38.0), None);
        assert_eq!(at(146.0), None);
    }
}
