// SPDX-License-Identifier: GPL-3.0-only

//! The list view's rows and section headers: where they are, what the keyboard reaches
//! and what a collapsed section hides. Without grouping there are only rows.

use cosmic::iced::widget::scrollable::{self, AbsoluteOffset};
use cosmic::iced::{Alignment, Length, Point, Rectangle, Size};
use cosmic::{Element, theme, widget};
use jiff::Zoned;
use rustc_hash::FxHashSet;

use super::{Command, Message, Mode, Tab, View, button_style};
use crate::columns::CONDENSED_WIDTH;
use crate::grouping::{GroupBy, GroupKey};
use crate::item::Item;
use crate::location::Location;
use crate::{fl, mouse_area};

/// Height of a section header.
pub(super) const GROUP_HEADER_HEIGHT: u16 = 32;

/// Height that a line of text found in a file adds to its row.
const MATCHING_LINE_HEIGHT: u16 = 18;

/// The sizes the list view draws with at the current view width.
pub(super) struct ListMetrics {
    pub condensed: bool,
    pub is_search: bool,
    pub icon_size: u16,
    pub row_height: u16,
}

/// A row or a section header, with its place in the list.
pub(super) enum ListEntry<'a> {
    Header {
        key: GroupKey,
        /// Items in the section, whether or not it is collapsed
        count: usize,
        rect: Rectangle,
    },
    Item {
        index: usize,
        item: &'a Item,
        rect: Rectangle,
    },
}

pub(super) struct ListLayout<'a> {
    /// Top to bottom, with a one pixel rule between neighbours
    pub entries: Vec<ListEntry<'a>>,
    /// Items left out because they are hidden files
    pub hidden: usize,
    pub height: f32,
}

/// A place the keyboard can be in a grouped list.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Stop {
    Header(GroupKey),
    Item(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Motion {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Tab {
    /// Whether this view can be grouped: the list view of a window, but not search
    /// results, which come in their own order.
    pub(crate) fn groups_offered(&self) -> bool {
        matches!(self.mode, Mode::App)
            && self.config.view == View::List
            && !matches!(self.location, Location::Search(..))
    }

    /// The grouping in effect: the folder's own choice, else the global default.
    pub(crate) fn group_by(&self) -> GroupBy {
        if self.groups_offered() {
            self.group_by_opt.unwrap_or(self.config.group_by)
        } else {
            GroupBy::None
        }
    }

    /// Takes the folder's stored choice, `None` for a folder that follows the default.
    pub(crate) fn set_group_by_choice(&mut self, choice: Option<GroupBy>) {
        let group_by = self.group_by();
        self.group_by_opt = choice;
        if self.group_by() != group_by {
            self.reset_groups();
            self.deselect_collapsed();
        }
    }

    /// Switches between list and grid view. Grid view shows every item, so what is
    /// collapsed in list view is deselected on the way back.
    pub(crate) fn set_view(&mut self, view: View) {
        self.config.view = view;
        self.deselect_collapsed();
    }

    /// All items in the order they are listed, each with its section when grouping.
    pub(super) fn grouped_items(&self) -> Option<Vec<(Option<GroupKey>, usize, &Item)>> {
        let group_by = self.group_by();
        let now = (group_by != GroupBy::None).then(Zoned::now);
        let mut items: Vec<_> = self
            .sorted_by_column()?
            .into_iter()
            .map(|(i, item)| {
                let key = now.as_ref().and_then(|now| group_by.key(item, now));
                (key, i, item)
            })
            .collect();
        if now.is_some() {
            // Stable, so the sort column orders the items within each section
            items.sort_by(|a, b| a.0.cmp(&b.0));
        }
        Some(items)
    }

    pub(super) fn list_metrics(&self) -> ListMetrics {
        let space_xxs = theme::spacing().space_xxs;
        let condensed = self.size_opt.get().map_or(0.0, |size| size.width) < CONDENSED_WIDTH;
        let is_search = matches!(self.location, Location::Search(..));
        let icon_size = if condensed || is_search {
            self.config.icon_sizes.list_condensed()
        } else {
            self.config.icon_sizes.list()
        };
        ListMetrics {
            condensed,
            is_search,
            icon_size,
            row_height: icon_size + 2 * space_xxs,
        }
    }

    /// Places the rows and headers of the list view and records the places on the items,
    /// for selection, navigation and scrolling. Items of collapsed sections have none.
    pub(super) fn arrange_list(&self) -> Option<ListLayout<'_>> {
        let space_s = theme::spacing().space_s;
        let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
        let width = size.width - f32::from(2 * space_s);
        let row_height = f32::from(self.list_metrics().row_height);

        let mut headers = self.group_headers.borrow_mut();
        headers.clear();

        let items = self.grouped_items()?;
        let mut entries: Vec<ListEntry<'_>> = Vec::with_capacity(items.len());
        let mut section: Option<(GroupKey, usize)> = None;
        let (mut y, mut row, mut hidden) = (0.0_f32, 0, 0);
        // The top of the next entry, below a rule if something is above it
        let place = |y: &mut f32, height: f32| {
            if *y > 0.0 {
                *y += 1.0;
            }
            let rect = Rectangle::new(Point::new(f32::from(space_s), *y), Size::new(width, height));
            *y += height;
            rect
        };

        for (key, index, item) in items {
            if item.hidden && !self.config.show_hidden {
                item.state.pos_opt.set(None);
                item.state.rect_opt.set(None);
                hidden += 1;
                continue;
            }

            if let Some(key) = key {
                if section.as_ref().is_none_or(|(current, _)| *current != key) {
                    let rect = place(&mut y, f32::from(GROUP_HEADER_HEIGHT));
                    headers.push((key.clone(), rect));
                    section = Some((key.clone(), entries.len()));
                    entries.push(ListEntry::Header {
                        key: key.clone(),
                        count: 0,
                        rect,
                    });
                }
                if let Some((_, header)) = section
                    && let Some(ListEntry::Header { count, .. }) = entries.get_mut(header)
                {
                    *count += 1;
                }
                if self.collapsed_groups.contains(&key) {
                    item.state.pos_opt.set(None);
                    item.state.rect_opt.set(None);
                    continue;
                }
            }

            let line_height = item
                .matching_line
                .as_ref()
                .map_or(0, |_| MATCHING_LINE_HEIGHT);
            let rect = place(&mut y, row_height + f32::from(line_height));
            item.state.pos_opt.set(Some((row, 0)));
            item.state.rect_opt.set(Some(rect));
            row += 1;
            entries.push(ListEntry::Item { index, item, rect });
        }

        Some(ListLayout {
            entries,
            hidden,
            height: y,
        })
    }

    pub(super) fn group_header_view(
        &self,
        key: &GroupKey,
        count: usize,
    ) -> Element<'static, Message> {
        let space_xxs = theme::spacing().space_xxs;
        let chevron = if self.collapsed_groups.contains(key) {
            "go-next-symbolic"
        } else {
            "go-down-symbolic"
        };
        let row = widget::row::with_children([
            widget::icon::from_name(chevron).size(16).icon().into(),
            widget::text::heading(key.label()).into(),
            widget::text::caption(fl!("group-count", items = count)).into(),
        ])
        .height(Length::Fixed(f32::from(GROUP_HEADER_HEIGHT)))
        .align_y(Alignment::Center)
        .spacing(space_xxs);

        let button = widget::button::custom(row)
            .width(Length::Fill)
            .height(Length::Fixed(f32::from(GROUP_HEADER_HEIGHT)))
            .padding([0, space_xxs])
            .class(button_style(
                self.focused_group.as_ref() == Some(key),
                false,
                false,
                true,
                true,
            ));

        let (press, double_click) = (key.clone(), key.clone());
        mouse_area::MouseArea::new(button)
            .on_press(move |_| Message::ToggleGroup(press.clone()))
            // The second of two quick clicks toggles again
            .on_double_click(move |_| Message::ToggleGroup(double_click.clone()))
            .into()
    }

    /// Items in collapsed sections, by index.
    pub(super) fn collapsed_indices(&self) -> FxHashSet<usize> {
        let group_by = self.group_by();
        if group_by == GroupBy::None || self.collapsed_groups.is_empty() {
            return FxHashSet::default();
        }
        let now = Zoned::now();
        self.items_opt
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, item)| {
                group_by
                    .key(item, &now)
                    .is_some_and(|key| self.collapsed_groups.contains(&key))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Nothing in a collapsed section stays selected or focused: what cannot be seen must
    /// not be acted on. Call after anything that can move an item into such a section.
    pub(crate) fn deselect_collapsed(&mut self) {
        if self.group_by() == GroupBy::None {
            self.focused_group = None;
            return;
        }
        let collapsed = self.collapsed_indices();
        if collapsed.is_empty() {
            return;
        }
        if let Some(items) = &mut self.items_opt {
            for &i in &collapsed {
                if let Some(item) = items.get_mut(i) {
                    item.state.selected = false;
                    item.state.highlighted = false;
                    item.state.overlaps_drag_rect = false;
                    item.state.pos_opt.set(None);
                    item.state.rect_opt.set(None);
                }
            }
        }
        if self.select_focus.is_some_and(|i| collapsed.contains(&i)) {
            self.select_focus = None;
            self.gallery = false;
        }
        self.clicked = self.clicked.filter(|i| !collapsed.contains(i));
        self.select_range = self
            .select_range
            .filter(|(a, b)| !collapsed.contains(a) && !collapsed.contains(b));
    }

    /// Expands the sections of selected items, so that what was selected by name, such as
    /// a renamed or pasted file, can be seen and scrolled to.
    pub(super) fn reveal_selected(&mut self) {
        let group_by = self.group_by();
        if group_by == GroupBy::None || self.collapsed_groups.is_empty() {
            return;
        }
        let now = Zoned::now();
        for item in self.items_opt.iter().flatten() {
            if item.state.selected
                && let Some(key) = group_by.key(item, &now)
            {
                self.collapsed_groups.remove(&key);
            }
        }
    }

    /// Forgets the header focus if its section is gone.
    pub(super) fn check_focused_group(&mut self) {
        if let Some(focused) = &self.focused_group {
            let exists = self
                .grouped_items()
                .into_iter()
                .flatten()
                .any(|(key, ..)| key.as_ref() == Some(focused));
            if !exists {
                self.focused_group = None;
            }
        }
    }

    /// Forgets collapsed sections and the header focus, for another grouping or folder.
    pub(super) fn reset_groups(&mut self) {
        self.collapsed_groups.clear();
        self.focused_group = None;
    }

    pub(super) fn set_group_collapsed(&mut self, key: GroupKey, collapse: bool) {
        if collapse {
            self.collapsed_groups.insert(key);
        } else {
            self.collapsed_groups.remove(&key);
        }
        self.deselect_collapsed();
        let Some(height) = self.arrange_list().map(|layout| layout.height) else {
            return;
        };
        // The list may have become shorter than where it was scrolled to
        if let Some(offset) = &mut self.scroll_opt
            && let Some(view) = self.item_view_size_opt.get()
        {
            offset.y = offset.y.min((height - view.height).max(0.0));
        }
    }

    /// Collapses or expands, whichever the section is not.
    pub(super) fn toggle_group(&mut self, key: GroupKey) {
        let collapse = !self.collapsed_groups.contains(&key);
        self.set_group_collapsed(key, collapse);
    }

    pub(super) fn header_rect(&self, key: &GroupKey) -> Option<Rectangle> {
        self.group_headers
            .borrow()
            .iter()
            .find(|(header, _)| header == key)
            .map(|&(_, rect)| rect)
    }

    /// What the keyboard moves through, top to bottom: the items of expanded sections, and
    /// the headers of collapsed sections and of the one that has the focus.
    fn group_stops(&self) -> Vec<Stop> {
        let mut stops = Vec::new();
        let mut section = None;
        for (key, i, item) in self.grouped_items().into_iter().flatten() {
            let Some(key) = key else {
                continue;
            };
            if item.hidden && !self.config.show_hidden {
                continue;
            }
            let collapsed = self.collapsed_groups.contains(&key);
            if section.as_ref() != Some(&key) {
                if collapsed || self.focused_group.as_ref() == Some(&key) {
                    stops.push(Stop::Header(key.clone()));
                }
                section = Some(key);
            }
            if !collapsed {
                stops.push(Stop::Item(i));
            }
        }
        stops
    }

    /// Moves the header focus to the section `key`; no item stays selected.
    fn focus_group(&mut self, key: GroupKey) {
        self.select_none();
        self.select_range = None;
        self.focused_group = Some(key);
    }

    fn select_item(&mut self, index: usize, mod_shift: bool) {
        self.focused_group = None;
        if let Some((row, col)) = self
            .items_opt
            .as_ref()
            .and_then(|items| items.get(index)?.state.pos_opt.get())
        {
            self.select_position(row, col, mod_shift);
        }
    }

    /// The item the keyboard is on: the focused one, else an end of the selection.
    fn current_item(&self, motion: Motion) -> Option<usize> {
        if self.select_focus.is_some() {
            return self.select_focus;
        }
        let items = self.items_opt.as_ref()?;
        let selected = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.state.selected)
            .filter_map(|(i, item)| Some((item.state.pos_opt.get()?, i)));
        if matches!(motion, Motion::Up | Motion::Left | Motion::PageUp) {
            selected.min()
        } else {
            selected.max()
        }
        .map(|(_, i)| i)
    }

    /// Keyboard navigation of a grouped list.
    ///
    /// Up, Down, Page Up, Page Down, Home and End follow the order on screen. Left goes
    /// from an item to its header and then collapses the section; Right expands it and then
    /// goes to its first item. With Shift only items are reached, and Left and Right
    /// extend the selection like Up and Down.
    pub(super) fn navigate_groups(&mut self, motion: Motion, mod_shift: bool) -> Vec<Command> {
        // Positions as of now, even if the view has not been drawn since a change
        let _ = self.arrange_list();

        let motion = match motion {
            Motion::Left if mod_shift => Motion::Up,
            Motion::Right if mod_shift => Motion::Down,
            motion => motion,
        };
        match motion {
            Motion::Left | Motion::Right => self.navigate_sideways(motion),
            _ => self.navigate_stops(motion, mod_shift),
        }

        let mut commands = Vec::new();
        if let Some(offset) = self.select_focus_scroll() {
            commands.push(Command::Iced(
                scrollable::scroll_to(
                    self.scrollable_id.clone(),
                    AbsoluteOffset {
                        x: Some(offset.x),
                        y: Some(offset.y),
                    },
                )
                .into(),
            ));
        }
        if let Some(id) = self.select_focus_id() {
            commands.push(Command::Iced(widget::button::focus(id).into()));
        } else if self.focused_group.is_some() {
            // Unfocus the button of the item left behind
            commands.push(Command::Iced(
                widget::button::focus(widget::Id::unique()).into(),
            ));
        }
        commands
    }

    fn navigate_sideways(&mut self, motion: Motion) {
        if let Some(key) = self.focused_group.clone() {
            let collapsed = self.collapsed_groups.contains(&key);
            if motion == Motion::Left {
                if !collapsed {
                    self.set_group_collapsed(key, true);
                }
            } else if collapsed {
                self.set_group_collapsed(key, false);
            } else {
                let first = self
                    .grouped_items()
                    .into_iter()
                    .flatten()
                    .find(|(group, _, item)| {
                        group.as_ref() == Some(&key) && item.state.pos_opt.get().is_some()
                    })
                    .map(|(_, i, _)| i);
                if let Some(first) = first {
                    self.select_item(first, false);
                }
            }
            return;
        }

        let Some(current) = self.current_item(motion) else {
            self.navigate_stops(Motion::First, false);
            return;
        };
        if motion == Motion::Left {
            let key = self
                .items_opt
                .as_ref()
                .and_then(|items| self.group_by().key(items.get(current)?, &Zoned::now()));
            if let Some(key) = key {
                self.focus_group(key);
            }
        }
    }

    fn navigate_stops(&mut self, motion: Motion, mod_shift: bool) {
        let stops = self.group_stops();
        let current = match &self.focused_group {
            Some(key) => stops
                .iter()
                .position(|stop| matches!(stop, Stop::Header(header) if header == key)),
            None => self
                .current_item(motion)
                .and_then(|i| stops.iter().position(|stop| *stop == Stop::Item(i))),
        };
        // A selection without a focus is narrowed to the end the movement starts from
        if self.select_focus.is_none()
            && let Some(Stop::Item(i)) = current.and_then(|current| stops.get(current))
        {
            self.select_item(*i, mod_shift);
        }

        // Shift selects a range of items, so it passes over headers
        let reachable = |stop: &Stop| !mod_shift || matches!(stop, Stop::Item(_));
        let first = || stops.iter().position(reachable);
        let next = |from: usize| {
            stops
                .iter()
                .enumerate()
                .skip(from + 1)
                .find(|(_, stop)| reachable(stop))
                .map(|(i, _)| i)
        };
        let previous = |to: usize| stops[..to].iter().rposition(reachable);
        let top = |stop: &Stop| match stop {
            Stop::Header(key) => self.header_rect(key).map(|rect| rect.y),
            Stop::Item(i) => self
                .items_opt
                .as_ref()
                .and_then(|items| items.get(*i)?.state.rect_opt.get())
                .map(|rect| rect.y),
        };
        let page = self
            .item_view_size_opt
            .get()
            .map_or(0.0, |size| size.height);
        let within_page = |a: usize, b: usize| {
            top(&stops[a])
                .zip(top(&stops[b]))
                .is_some_and(|(a, b)| (a - b).abs() <= page)
        };

        let target = match (motion, current) {
            (Motion::Last, _) => stops.iter().rposition(reachable),
            (Motion::First, _) | (_, None) => first(),
            (Motion::Up, Some(current)) => previous(current).or(Some(current)),
            (Motion::Down, Some(current)) => next(current).or(Some(current)),
            // A page is as many places as fit in the view, and at least one
            (Motion::PageUp, Some(current)) => (0..current)
                .find(|&i| reachable(&stops[i]) && within_page(current, i))
                .or_else(|| previous(current))
                .or(Some(current)),
            (Motion::PageDown, Some(current)) => (current + 1..stops.len())
                .rev()
                .find(|&i| reachable(&stops[i]) && within_page(current, i))
                .or_else(|| next(current))
                .or(Some(current)),
            (Motion::Left | Motion::Right, Some(current)) => Some(current),
        };

        match target.and_then(|target| stops.get(target)) {
            Some(Stop::Header(key)) => self.focus_group(key.clone()),
            Some(&Stop::Item(i)) => self.select_item(i, mod_shift),
            None => {}
        }
    }

    /// Type-ahead in a grouped list: like [`Tab::select_by_prefix`], searching the shown
    /// items from top to bottom.
    pub(super) fn select_shown_by_prefix(&mut self, prefix_lower: &str) -> bool {
        let mut order = Vec::new();
        // Where a search from the focused header starts
        let mut header_start = None;
        for (key, i, item) in self.grouped_items().into_iter().flatten() {
            if header_start.is_none() && self.focused_group.is_some() && key == self.focused_group {
                header_start = Some(order.len());
            }
            let shown = !item.hidden || self.config.show_hidden;
            if shown && key.is_some_and(|key| !self.collapsed_groups.contains(&key)) {
                order.push(i);
            }
        }
        let focus = self
            .select_focus
            .take()
            .and_then(|focus| order.iter().position(|&i| i == focus));
        self.select_none();

        let Some(items) = &mut self.items_opt else {
            return false;
        };
        let mut find = |prefix: &str, start: usize| {
            let start = start.min(order.len());
            let found = order[start..]
                .iter()
                .chain(&order[..start])
                .copied()
                .find(|&i| items[i].name.to_lowercase().starts_with(prefix));
            if let Some(i) = found {
                items[i].state.selected = true;
            }
            found
        };

        let after_focus = focus.map_or_else(|| header_start.unwrap_or(0), |focus| focus + 1);
        let from_focus = focus.unwrap_or_else(|| header_start.unwrap_or(0));
        let mut chars = prefix_lower.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        let single_char = prefix_lower.chars().count() == 1;
        let mut found = find(
            prefix_lower,
            if single_char { after_focus } else { from_focus },
        );
        // Repeating one character cycles through the items that start with it
        if found.is_none() && !single_char && chars.all(|c| c == first) {
            found = find(&first.to_string(), after_focus);
        }
        self.select_focus = found;
        found.is_some()
    }
}

#[cfg(test)]
mod tests;
