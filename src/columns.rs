// SPDX-License-Identifier: GPL-3.0-only

//! List view columns: which are shown, how wide they are, and the header that resizes them.
//!
//! Name always fills the space the other columns leave, so a column's divider is at its left
//! edge: dragging it moves the boundary with the cursor and Name gives or takes the difference.

use cosmic::iced::core::event::Event;
use cosmic::iced::core::mouse::{self, click};
use cosmic::iced::core::renderer::{self, Quad, Renderer as _};
use cosmic::iced::core::widget::{Operation, Tree, tree};
use cosmic::iced::core::{
    Clipboard, Layout, Length, Point, Rectangle, Shell, Size, Vector, Widget, layout, overlay,
};
use cosmic::{Element, Renderer, Theme};
use serde::{Deserialize, Serialize};

use crate::tab::HeadingOptions;

/// Narrowest a column can be made.
pub const MIN_COLUMN_WIDTH: f32 = 64.0;
/// Narrowest the Size column can be while it shows every byte, wide enough for terabytes.
pub const EXACT_SIZE_WIDTH: f32 = 176.0;
/// Narrower views use the condensed layout, which has no columns.
pub const CONDENSED_WIDTH: f32 = 600.0;
/// Space that widening other columns leaves to Name.
const NAME_RESERVE: f32 = 220.0;
/// Least Name keeps before the last columns are left out of a narrow view.
const NAME_MINIMUM: f32 = 100.0;
/// Combined width of the default columns, which are never shrunk to make room for Name.
const DEFAULT_DATA_WIDTH: f32 = 300.0;
/// Distance from a divider within which it can be grabbed.
const DIVIDER_REACH: f32 = 4.0;

/// Columns the user can show and hide, in display order. Name is always shown. The last ones
/// are the first to go where not all fit.
pub const OPTIONAL_COLUMNS: [HeadingOptions; 7] = [
    HeadingOptions::Modified,
    HeadingOptions::Created,
    HeadingOptions::Type,
    HeadingOptions::Size,
    HeadingOptions::Owner,
    HeadingOptions::Permissions,
    HeadingOptions::Extension,
];

/// The user's list view columns.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ColumnConfig {
    pub show_modified: bool,
    pub show_created: bool,
    pub show_type: bool,
    pub show_size: bool,
    pub show_owner: bool,
    pub show_permissions: bool,
    pub show_extension: bool,
    pub modified_width: u16,
    pub created_width: u16,
    pub type_width: u16,
    pub size_width: u16,
    pub owner_width: u16,
    pub permissions_width: u16,
    pub extension_width: u16,
}

impl ColumnConfig {
    pub const DEFAULT: Self = Self {
        show_modified: true,
        show_created: false,
        show_type: false,
        show_size: true,
        show_owner: false,
        show_permissions: false,
        show_extension: false,
        modified_width: 200,
        created_width: 200,
        type_width: 150,
        size_width: 100,
        owner_width: 120,
        permissions_width: 130,
        extension_width: 100,
    };

    /// Whether `column` is shown. Columns that cannot be hidden are always shown.
    pub const fn shows(&self, column: HeadingOptions) -> bool {
        match column {
            HeadingOptions::Name | HeadingOptions::TrashedOn => true,
            HeadingOptions::Modified => self.show_modified,
            HeadingOptions::Created => self.show_created,
            HeadingOptions::Type => self.show_type,
            HeadingOptions::Size => self.show_size,
            HeadingOptions::Owner => self.show_owner,
            HeadingOptions::Permissions => self.show_permissions,
            HeadingOptions::Extension => self.show_extension,
        }
    }

    pub const fn toggle(&mut self, column: HeadingOptions) {
        match column {
            HeadingOptions::Name | HeadingOptions::TrashedOn => {}
            HeadingOptions::Modified => self.show_modified = !self.show_modified,
            HeadingOptions::Created => self.show_created = !self.show_created,
            HeadingOptions::Type => self.show_type = !self.show_type,
            HeadingOptions::Size => self.show_size = !self.show_size,
            HeadingOptions::Owner => self.show_owner = !self.show_owner,
            HeadingOptions::Permissions => self.show_permissions = !self.show_permissions,
            HeadingOptions::Extension => self.show_extension = !self.show_extension,
        }
    }

    /// Stored width of a column other than Name. Trashed takes the place of Modified.
    const fn width(&self, column: HeadingOptions) -> u16 {
        match column {
            HeadingOptions::Name => 0,
            HeadingOptions::Modified | HeadingOptions::TrashedOn => self.modified_width,
            HeadingOptions::Created => self.created_width,
            HeadingOptions::Type => self.type_width,
            HeadingOptions::Size => self.size_width,
            HeadingOptions::Owner => self.owner_width,
            HeadingOptions::Permissions => self.permissions_width,
            HeadingOptions::Extension => self.extension_width,
        }
    }

    const fn set_width(&mut self, column: HeadingOptions, width: u16) {
        match column {
            HeadingOptions::Name | HeadingOptions::TrashedOn => {}
            HeadingOptions::Modified => self.modified_width = width,
            HeadingOptions::Created => self.created_width = width,
            HeadingOptions::Type => self.type_width = width,
            HeadingOptions::Size => self.size_width = width,
            HeadingOptions::Owner => self.owner_width = width,
            HeadingOptions::Permissions => self.permissions_width = width,
            HeadingOptions::Extension => self.extension_width = width,
        }
    }

    pub const fn reset_width(&mut self, column: HeadingOptions) {
        self.set_width(column, Self::DEFAULT.width(column));
    }
}

impl Default for ColumnConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The columns right of Name as drawn in a view of a given width. The header and the rows are
/// both built from this.
#[derive(Clone, Debug, PartialEq)]
pub struct ListColumns {
    pub columns: Vec<(HeadingOptions, f32)>,
    /// Most the columns may take together.
    budget: f32,
    /// Narrowest the Size column may be.
    size_floor: f32,
}

impl ListColumns {
    /// `shown` are the columns in display order, `inset` the space on each side of a row and
    /// `gap` the space between row cells. Stored widths that do not fit are shrunk towards
    /// [`MIN_COLUMN_WIDTH`] without changing `config`. Where even that leaves no room for Name,
    /// the last columns are left out.
    #[cfg(test)]
    pub fn new(
        config: &ColumnConfig,
        shown: &[HeadingOptions],
        view_width: f32,
        inset: f32,
        gap: f32,
    ) -> Self {
        Self::with_size_floor(config, shown, view_width, inset, gap, MIN_COLUMN_WIDTH)
    }

    /// As [`Self::new`], with a Size column that is never narrower than `size_floor`.
    pub fn with_size_floor(
        config: &ColumnConfig,
        shown: &[HeadingOptions],
        view_width: f32,
        inset: f32,
        gap: f32,
        size_floor: f32,
    ) -> Self {
        let mut layout = Self {
            columns: Vec::new(),
            budget: 0.0,
            size_floor,
        };
        let mut room = view_width.max(CONDENSED_WIDTH) - 2.0 * inset - NAME_MINIMUM;
        let fitting = shown
            .iter()
            .take_while(|&&column| {
                room -= layout.floor(column) + gap;
                room >= 0.0
            })
            .count();
        let shown = &shown[..fitting];
        let count = shown.len() as f32;
        let budget =
            (view_width - 2.0 * inset - NAME_RESERVE - count * gap).max(DEFAULT_DATA_WIDTH);
        layout.budget = budget;
        let mut columns: Vec<_> = shown
            .iter()
            .map(|&column| {
                let width = f32::from(config.width(column)).max(layout.floor(column));
                (column, width)
            })
            .collect();
        let total: f32 = columns.iter().map(|(_, width)| width).sum();
        if total > budget {
            let minimum: f32 = shown.iter().map(|&column| layout.floor(column)).sum();
            let scale = ((budget - minimum) / (total - minimum)).max(0.0);
            for (column, width) in &mut columns {
                let floor = layout.floor(*column);
                *width = (floor + (*width - floor) * scale).floor();
            }
        }
        layout.columns = columns;
        layout
    }

    /// Narrowest `column` may be.
    fn floor(&self, column: HeadingOptions) -> f32 {
        if column == HeadingOptions::Size {
            self.size_floor
        } else {
            MIN_COLUMN_WIDTH
        }
    }

    /// Stores a new width for `column`, limited to what fits. The other columns keep the
    /// width they are drawn with, so only the dragged divider moves.
    pub fn resize(&self, config: &mut ColumnConfig, column: HeadingOptions, width: f32) {
        if !self.columns.iter().any(|&(shown, _)| shown == column) {
            return;
        }
        let mut others = 0.0;
        for &(shown, drawn) in &self.columns {
            if shown != column {
                config.set_width(shown, drawn as u16);
                others += drawn;
            }
        }
        let minimum = self.floor(column);
        let maximum = (self.budget - others).max(minimum);
        config.set_width(column, width.clamp(minimum, maximum) as u16);
    }

    /// Widths of the header cells right of Name. Rows have a `gap` between their cells; the
    /// header has it too, except before the last column, so headings sit where they always have.
    pub fn header_widths(&self, gap: f32) -> impl Iterator<Item = (HeadingOptions, f32)> {
        let count = self.columns.len();
        self.columns
            .iter()
            .enumerate()
            .map(move |(i, &(column, width))| {
                (column, if i + 2 < count { width + gap } else { width })
            })
    }
}

#[derive(Clone, Copy)]
struct Drag {
    column: HeadingOptions,
    press_x: f32,
    start_width: f32,
    moved: bool,
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
    hovered: Option<HeadingOptions>,
    last_click: Option<mouse::Click>,
}

/// A header row with draggable dividers. The row holds the Name heading followed by one cell
/// per entry of `columns`; each of those cells has a divider at its left edge.
pub struct ResizableHeader<'a, Message> {
    row: Element<'a, Message>,
    columns: Vec<(HeadingOptions, f32)>,
    on_resize: Box<dyn Fn(HeadingOptions, f32) -> Message + 'a>,
    on_resize_end: Message,
    on_reset: Box<dyn Fn(HeadingOptions) -> Message + 'a>,
}

impl<'a, Message> ResizableHeader<'a, Message> {
    /// `columns` gives each column's width. `on_resize` is sent while a divider is dragged,
    /// `on_resize_end` when it is released and `on_reset` when it is double-clicked.
    pub fn new(
        row: impl Into<Element<'a, Message>>,
        columns: Vec<(HeadingOptions, f32)>,
        on_resize: impl Fn(HeadingOptions, f32) -> Message + 'a,
        on_resize_end: Message,
        on_reset: impl Fn(HeadingOptions) -> Message + 'a,
    ) -> Self {
        Self {
            row: row.into(),
            columns,
            on_resize: Box::new(on_resize),
            on_resize_end,
            on_reset: Box::new(on_reset),
        }
    }

    /// The column, width and position of the divider under `point`.
    fn divider_at(&self, layout: Layout<'_>, point: Point) -> Option<(HeadingOptions, f32, f32)> {
        if !layout.bounds().contains(point) {
            return None;
        }
        self.columns
            .iter()
            .zip(layout.children().skip(1))
            .map(|(&(column, width), cell)| (column, width, cell.bounds().x))
            .find(|&(_, _, x)| (point.x - x).abs() <= DIVIDER_REACH)
    }

    fn divider_x(&self, layout: Layout<'_>, column: HeadingOptions) -> Option<f32> {
        self.columns
            .iter()
            .zip(layout.children().skip(1))
            .find(|((shown, _), _)| *shown == column)
            .map(|(_, cell)| cell.bounds().x)
    }
}

impl<Message: Clone> Widget<Message, Theme, Renderer> for ResizableHeader<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.row)]
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_mut(&mut self.row));
    }

    fn size(&self) -> Size<Length> {
        self.row.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.row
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
        self.row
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
        match event {
            // Handled before the headings see it, which would otherwise change the sort
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(point) = cursor.position()
                    && let Some((column, width, _)) = self.divider_at(layout, point)
                {
                    let click = mouse::Click::new(point, mouse::Button::Left, state.last_click);
                    if click.kind() == click::Kind::Double {
                        state.last_click = None;
                        state.drag = None;
                        shell.publish((self.on_reset)(column));
                    } else {
                        state.last_click = Some(click);
                        state.drag = Some(Drag {
                            column,
                            press_x: point.x,
                            start_width: width,
                            moved: false,
                        });
                    }
                    shell.capture_event();
                    return;
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(drag) = &mut state.drag {
                    let offset = drag.press_x - position.x;
                    if drag.moved || offset != 0.0 {
                        drag.moved = true;
                        state.last_click = None;
                        shell.publish((self.on_resize)(drag.column, drag.start_width + offset));
                    }
                    shell.capture_event();
                    return;
                }
                let hovered = cursor
                    .position()
                    .and_then(|point| self.divider_at(layout, point))
                    .map(|(column, ..)| column);
                if hovered != state.hovered {
                    state.hovered = hovered;
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.drag.take() {
                    if drag.moved {
                        shell.publish(self.on_resize_end.clone());
                    }
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
            }
            _ => {}
        }

        self.row.as_widget_mut().update(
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
        let over_divider = cursor
            .position()
            .is_some_and(|point| self.divider_at(layout, point).is_some());
        if over_divider || tree.state.downcast_ref::<State>().drag.is_some() {
            return mouse::Interaction::ResizingHorizontally;
        }
        self.row.as_widget().mouse_interaction(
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
        self.row.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );

        // A divider is only drawn while it is hovered or dragged
        let state = tree.state.downcast_ref::<State>();
        let active = state.drag.map(|drag| drag.column).or_else(|| {
            cursor
                .position()
                .and_then(|point| self.divider_at(layout, point))
                .map(|(column, ..)| column)
        });
        if let Some(x) = active.and_then(|column| self.divider_x(layout, column)) {
            let bounds = layout.bounds();
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle::new(
                        Point::new(x - 1.0, bounds.y),
                        Size::new(2.0, bounds.height),
                    ),
                    ..Default::default()
                },
                cosmic::iced::Color::from(theme.cosmic().accent_color()),
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.row.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: Clone + 'a> From<ResizableHeader<'a, Message>> for Element<'a, Message> {
    fn from(header: ResizableHeader<'a, Message>) -> Self {
        Element::new(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HeadingOptions::{
        Created, Extension, Modified, Owner, Permissions, Size as SizeColumn, Type,
    };

    const FOUR: [HeadingOptions; 4] = [Modified, Created, Type, SizeColumn];

    fn widths(columns: &ListColumns) -> Vec<f32> {
        columns.columns.iter().map(|&(_, width)| width).collect()
    }

    #[test]
    fn default_columns_are_not_shrunk_at_any_width_that_shows_them() {
        let config = ColumnConfig::default();
        // Including generous theme spacing at the narrowest non-condensed width
        for (inset, gap) in [(16.0, 4.0), (24.0, 8.0), (40.0, 16.0)] {
            for view_width in [CONDENSED_WIDTH, 900.0, 2000.0] {
                let layout =
                    ListColumns::new(&config, &[Modified, SizeColumn], view_width, inset, gap);
                assert_eq!(widths(&layout), [200.0, 100.0]);
                let header: Vec<_> = layout.header_widths(gap).collect();
                assert_eq!(header, [(Modified, 200.0), (SizeColumn, 100.0)]);
            }
        }
    }

    #[test]
    fn columns_that_do_not_fit_are_shrunk_without_changing_the_settings() {
        let config = ColumnConfig::default();
        let layout = ListColumns::new(&config, &FOUR, CONDENSED_WIDTH, 24.0, 8.0);
        let drawn = widths(&layout);
        assert!(
            drawn.iter().all(|&width| width >= MIN_COLUMN_WIDTH),
            "{drawn:?}"
        );
        assert!(drawn.iter().sum::<f32>() <= layout.budget, "{drawn:?}");
        assert_eq!(config, ColumnConfig::default());

        // With room, the stored widths are used as they are
        let layout = ListColumns::new(&config, &OPTIONAL_COLUMNS, 1400.0, 24.0, 8.0);
        assert_eq!(
            widths(&layout),
            [200.0, 200.0, 150.0, 100.0, 120.0, 130.0, 100.0]
        );
    }

    #[test]
    fn narrow_views_leave_out_the_last_columns_to_keep_the_name() {
        let config = ColumnConfig::default();
        // The spacings of the compact, standard and spacious themes
        for (inset, gap) in [(12.0, 4.0), (24.0, 8.0), (36.0, 12.0)] {
            for size_floor in [MIN_COLUMN_WIDTH, EXACT_SIZE_WIDTH] {
                let mut most = 0;
                for view_width in [CONDENSED_WIDTH, 660.0, 720.0, 800.0, 1000.0] {
                    let layout = ListColumns::with_size_floor(
                        &config,
                        &OPTIONAL_COLUMNS,
                        view_width,
                        inset,
                        gap,
                        size_floor,
                    );
                    let drawn: Vec<_> = layout.columns.iter().map(|&(shown, _)| shown).collect();
                    assert_eq!(drawn, OPTIONAL_COLUMNS[..drawn.len()]);
                    // Those up to Size always fit, and a wider view never shows fewer
                    assert!(drawn.len() >= most.max(4), "{view_width}: {drawn:?}");
                    most = drawn.len();
                    let used = widths(&layout).iter().sum::<f32>() + drawn.len() as f32 * gap;
                    let name = view_width - 2.0 * inset - used;
                    assert!(name >= NAME_MINIMUM, "{view_width}: {name} left for Name");
                }
                assert_eq!(most, OPTIONAL_COLUMNS.len());
            }
        }
    }

    #[test]
    fn a_size_column_with_every_byte_is_not_shrunk_below_its_floor() {
        let mut config = ColumnConfig::default();
        for view_width in [CONDENSED_WIDTH, 800.0, 1200.0] {
            for shown in [&[Modified, SizeColumn][..], &FOUR] {
                let layout = ListColumns::with_size_floor(
                    &config,
                    shown,
                    view_width,
                    24.0,
                    8.0,
                    EXACT_SIZE_WIDTH,
                );
                let drawn = widths(&layout);
                assert_eq!(drawn.last(), Some(&EXACT_SIZE_WIDTH), "{drawn:?}");
                assert!(drawn.iter().all(|&width| width >= MIN_COLUMN_WIDTH));
            }
        }
        // The stored width is kept for when the sizes are short again
        assert_eq!(config, ColumnConfig::default());

        let shown = [Modified, SizeColumn];
        let layout =
            ListColumns::with_size_floor(&config, &shown, 900.0, 24.0, 8.0, EXACT_SIZE_WIDTH);
        layout.resize(&mut config, SizeColumn, 70.0);
        assert_eq!(config.size_width, EXACT_SIZE_WIDTH as u16);
    }

    #[test]
    fn header_has_row_gaps_except_before_the_last_column() {
        let layout = ListColumns::new(
            &ColumnConfig::default(),
            &[Modified, Type, Owner, Permissions, Extension],
            1200.0,
            24.0,
            8.0,
        );
        let header: Vec<_> = layout.header_widths(8.0).collect();
        assert_eq!(
            header,
            [
                (Modified, 208.0),
                (Type, 158.0),
                (Owner, 128.0),
                (Permissions, 130.0),
                (Extension, 100.0)
            ]
        );
    }

    #[test]
    fn resizing_is_limited_to_the_minimum_and_to_the_room_available() {
        let mut config = ColumnConfig::default();
        let shown = [Modified, SizeColumn];
        let layout = ListColumns::new(&config, &shown, 900.0, 24.0, 8.0);

        layout.resize(&mut config, Modified, 260.0);
        assert_eq!((config.modified_width, config.size_width), (260, 100));
        layout.resize(&mut config, Modified, -50.0);
        assert_eq!(config.modified_width, MIN_COLUMN_WIDTH as u16);
        // 900 - 2 * 24 - 220 - 2 * 8 = 616, less the 100 px Size column
        layout.resize(&mut config, Modified, 5000.0);
        assert_eq!(config.modified_width, 516);

        // A column that is not shown cannot be resized
        let before = config;
        layout.resize(&mut config, Type, 300.0);
        assert_eq!(config, before);

        config.reset_width(Modified);
        assert_eq!(config, ColumnConfig::default());
    }

    #[test]
    fn resizing_a_shrunk_layout_keeps_the_other_columns_as_drawn() {
        let mut config = ColumnConfig::default();
        let layout = ListColumns::new(&config, &FOUR, 700.0, 24.0, 8.0);
        let drawn = widths(&layout);
        layout.resize(&mut config, SizeColumn, drawn[3] - 5.0);
        let after = ListColumns::new(&config, &FOUR, 700.0, 24.0, 8.0);
        assert_eq!(
            widths(&after),
            [drawn[0], drawn[1], drawn[2], (drawn[3] - 5.0).max(64.0)]
        );
    }
}
