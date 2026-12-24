//! The open tabs. Each shows one pane, or two side by side in a split view.

use cosmic::widget::segmented_button::{Entity, Model, ReorderEvent, SingleSelect};
use std::collections::HashMap;
use std::ops::Deref;

use crate::split::Split;
use crate::tab::Tab;

/// The pane that the button of a tab in the tab bar stands for: the focused one.
struct BarPane(Entity);

/// The panes of all tabs, and the splits that show two of them as one tab.
///
/// Reads go to the model of the panes, whose active item is the focused pane. The tab bar
/// has a model of its own, because libcosmic draws a button for every item of a model.
/// Every change goes through a method here, which brings the tab bar up to date.
#[derive(Default)]
pub struct Tabs {
    panes: Model<SingleSelect>,
    splits: Vec<Split>,
    bar: Model<SingleSelect>,
}

impl Deref for Tabs {
    type Target = Model<SingleSelect>;

    fn deref(&self) -> &Self::Target {
        &self.panes
    }
}

impl Tabs {
    /// Adds a tab at the end.
    pub fn insert(&mut self, title: String, tab: Tab) -> Entity {
        let entity = self.panes.insert().text(title).data(tab).id();
        self.sync();
        entity
    }

    pub fn data_mut<Data: 'static>(&mut self, pane: Entity) -> Option<&mut Data> {
        self.panes.data_mut(pane)
    }

    pub fn active_data_mut<Data: 'static>(&mut self) -> Option<&mut Data> {
        self.panes.active_data_mut()
    }

    pub fn text_set(&mut self, pane: Entity, title: String) {
        self.panes.text_set(pane, title);
        self.sync();
    }

    /// Focuses a pane, showing its tab.
    pub fn activate(&mut self, pane: Entity) {
        self.panes.activate(pane);
        self.sync();
    }

    /// Removes a pane. The other pane of a split view becomes an unsplit tab in its place.
    pub fn remove(&mut self, pane: Entity) {
        self.splits.retain(|split| split.pane_of(pane).is_none());
        self.panes.remove(pane);
        self.sync();
    }

    /// The split view of the shown tab.
    pub fn split(&self) -> Option<Split> {
        self.split_of(self.panes.active())
    }

    /// The split view that has `pane`.
    pub fn split_of(&self, pane: Entity) -> Option<Split> {
        self.splits
            .iter()
            .copied()
            .find(|split| split.pane_of(pane).is_some())
    }

    /// Shows the unsplit tab `other` as the second pane of the unsplit tab `pane`.
    pub fn join(&mut self, pane: Entity, other: Entity) {
        debug_assert!(self.split_of(pane).is_none() && self.split_of(other).is_none());
        self.splits.push(Split::new(pane, other));
        self.sync();
    }

    /// Changes the split view of the shown tab, if it has one, and returns it.
    pub fn edit_split(&mut self, edit: impl FnOnce(&mut Split)) -> Option<Split> {
        let active = self.panes.active();
        let split = self
            .splits
            .iter_mut()
            .find(|split| split.pane_of(active).is_some())?;
        edit(split);
        self.sync();
        self.split()
    }

    /// Whether any split view compares its panes.
    pub fn comparing(&self) -> bool {
        self.splits.iter().any(|split| split.compare)
    }

    /// The model of the tab bar, with one item for each tab.
    pub fn bar(&self) -> &Model<SingleSelect> {
        &self.bar
    }

    /// The pane to use for each item of the tab bar.
    pub fn bar_panes(&self) -> HashMap<Entity, Entity> {
        self.bar
            .iter()
            .filter_map(|item| Some((item, self.bar_pane(item)?)))
            .collect()
    }

    /// The focused pane of the tab `offset` places after the shown one, going around the ends.
    pub fn neighbor(&self, offset: isize) -> Option<Entity> {
        let panes: Vec<Entity> = self
            .bar
            .iter()
            .filter_map(|item| self.bar_pane(item))
            .collect();
        let shown = panes.iter().position(|pane| self.panes.is_active(*pane))?;
        let count = isize::try_from(panes.len()).ok()?;
        let place = (isize::try_from(shown).ok()? + offset).rem_euclid(count);
        panes.get(usize::try_from(place).ok()?).copied()
    }

    /// Moves a tab of the tab bar with its panes and returns its focused pane.
    pub fn reorder(&mut self, event: ReorderEvent) -> Option<Entity> {
        if !self
            .bar
            .reorder(event.dragged, event.target, event.position)
        {
            return None;
        }
        self.order_panes();
        self.bar_pane(event.dragged)
    }

    fn bar_pane(&self, item: Entity) -> Option<Entity> {
        self.bar.data::<BarPane>(item).map(|BarPane(pane)| *pane)
    }

    /// The panes shown together with `pane`, from the left.
    fn shown_with(&self, pane: Entity) -> Vec<Entity> {
        self.split_of(pane)
            .map_or_else(|| vec![pane], |split| split.panes.to_vec())
    }

    /// Puts the panes in the order of the tab bar.
    fn order_panes(&mut self) {
        let order: Vec<Entity> = self
            .bar
            .iter()
            .filter_map(|item| self.bar_pane(item))
            .flat_map(|pane| self.shown_with(pane))
            .collect();
        for (place, pane) in (0u16..).zip(order) {
            self.panes.position_set(pane, place);
        }
    }

    /// Brings the splits and the tab bar in line with the panes. An item stays the same
    /// for as long as its tab is open, since the tab bar keeps its state by item.
    fn sync(&mut self) {
        let active = self.panes.active();
        for split in &mut self.splits {
            if let Some(pane) = split.pane_of(active) {
                split.focused = pane;
            }
        }

        let mut tabs: Vec<Vec<Entity>> = Vec::new();
        for pane in self.panes.iter() {
            if !tabs.iter().any(|tab| tab.contains(&pane)) {
                tabs.push(self.shown_with(pane));
            }
        }

        let gone: Vec<Entity> = self
            .bar
            .iter()
            .filter(|item| {
                self.bar_pane(*item)
                    .is_none_or(|pane| !self.panes.contains_item(pane))
            })
            .collect();
        for item in gone {
            self.bar.remove(item);
        }

        let mut kept = Vec::with_capacity(tabs.len());
        for (place, tab) in (0u16..).zip(&tabs) {
            let title = tab
                .iter()
                .filter_map(|pane| self.panes.text(*pane))
                .collect::<Vec<_>>()
                .join(" | ");
            let focused = self
                .split_of(tab[0])
                .map_or(tab[0], |split| split.panes[split.focused]);
            let existing = self
                .bar
                .iter()
                .find(|item| self.bar_pane(*item).is_some_and(|pane| tab.contains(&pane)));
            let item = existing.unwrap_or_else(|| self.bar.insert().closable().id());
            self.bar.text_set(item, title);
            self.bar.data_set(item, BarPane(focused));
            self.bar.position_set(item, place);
            if tab.contains(&active) {
                self.bar.activate(item);
            }
            kept.push(item);
        }
        let joined: Vec<Entity> = self
            .bar
            .iter()
            .filter(|item| !kept.contains(item))
            .collect();
        for item in joined {
            self.bar.remove(item);
        }
        self.order_panes();
    }
}
