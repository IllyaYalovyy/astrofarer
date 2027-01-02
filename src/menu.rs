// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::Core;
use cosmic::iced::keyboard::Modifiers;
use cosmic::iced::window;
use cosmic::widget::button::Catalog as _;
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::menu::{self, ItemHeight, ItemWidth, MenuBar};
use cosmic::widget::tooltip::Position;
use cosmic::widget::{self, responsive_menu_bar};
use cosmic::{Element, theme};
use std::collections::HashMap;

use crate::app::{Action, Message};
use crate::columns::{ColumnConfig, OPTIONAL_COLUMNS};
use crate::config::{Config, ContextActionPreset};
use crate::fl;
use crate::grouping::GroupBy;
use crate::item::ItemMetadata;
use crate::location::{Location, SearchLocation};
use crate::tab::{self, HeadingOptions, LocationMenuAction, Tab};
use crate::templates::Templates;

/// A new id for the menu bar, to be taken whenever its tools change and kept in between.
///
/// An open menu remembers positions in its bar, and libcosmic panics when they are gone, so a
/// bar with other entries must not take over the state of the one before. That state follows the
/// text of an id. The width by which libcosmic folds a bar follows the number that each id gets
/// when it is made, so an id made for every draw would never fold.
pub fn new_menu_bar_id() -> widget::Id {
    widget::Id::new(format!("menu-bar-{:?}", widget::Id::unique()))
}

/// The popup of a menu that this message of the menu bar opens. Submenus belong to it.
#[cfg(feature = "wayland")]
pub fn opened_popup(
    action: &cosmic::surface::Action<Message>,
    main_window: Option<window::Id>,
) -> Option<window::Id> {
    use cosmic::iced::platform_specific::runtime::wayland::popup::SctkPopupSettings;

    let cosmic::surface::Action::Popup(settings, ..) = action else {
        return None;
    };
    let settings = settings.downcast_ref::<Box<dyn Fn() -> SctkPopupSettings + Send + Sync>>()?();
    (Some(settings.parent) == main_window).then_some(settings.id)
}

const fn menu_button_optional(
    label: String,
    action: Action,
    enabled: bool,
) -> menu::Item<Action, String> {
    if enabled {
        menu::Item::Button(label, None, action)
    } else {
        menu::Item::ButtonDisabled(label, None, action)
    }
}

/// A check box for each column that can be hidden.
fn column_items<A: MenuAction>(
    columns: &ColumnConfig,
    enabled: bool,
    action: impl Fn(Action) -> A,
) -> Vec<menu::Item<A, String>> {
    OPTIONAL_COLUMNS
        .into_iter()
        .map(|column| {
            menu::Item::Entry(
                menu::Entry::new(column.to_string(), action(Action::ToggleColumn(column)))
                    .checked(columns.shows(column))
                    .enabled(enabled),
            )
        })
        .collect()
}

/// The labels and checked state of the grouping choices for this tab.
fn group_by_entries(tab: Option<&Tab>) -> impl Iterator<Item = (String, bool, GroupBy)> {
    let current = tab.map(Tab::group_by);
    let trash = tab.is_some_and(|tab| tab.location.is_trash());
    GroupBy::ALL
        .into_iter()
        .map(move |group_by| (group_by.label(trash), current == Some(group_by), group_by))
}

/// The "Group by" entries, with the choice in effect checked.
fn group_by_items<A: MenuAction>(
    tab: Option<&Tab>,
    action: impl Fn(Action) -> A,
) -> Vec<menu::Item<A, String>> {
    let enabled = tab.is_some_and(Tab::groups_offered);
    group_by_entries(tab)
        .map(|(label, checked, group_by)| {
            menu::Item::Entry(
                menu::Entry::new(label, action(Action::SetGroupBy(group_by)))
                    .checked(checked)
                    .enabled(enabled),
            )
        })
        .collect()
}

/// Menu of the list view header.
pub fn column_context_menu(columns: &ColumnConfig) -> Vec<menu::Tree<tab::Message>> {
    menu::items(&HashMap::new(), column_items(columns, true, TabAction))
}

/// The entries that sort by a column, in fixed slots. The tab may not offer all of them.
fn sort_entries(trash: bool) -> [(String, HeadingOptions); 8] {
    let time = if trash {
        (fl!("sort-by-trashed"), HeadingOptions::TrashedOn)
    } else {
        (fl!("sort-by-modified"), HeadingOptions::Modified)
    };
    [
        (fl!("sort-by-name"), HeadingOptions::Name),
        time,
        (fl!("sort-by-size"), HeadingOptions::Size),
        (fl!("sort-by-type"), HeadingOptions::Type),
        (fl!("sort-by-created"), HeadingOptions::Created),
        (fl!("sort-by-owner"), HeadingOptions::Owner),
        (fl!("sort-by-permissions"), HeadingOptions::Permissions),
        (fl!("sort-by-extension"), HeadingOptions::Extension),
    ]
}

/// The fixed rows of the Sort menu, including those the tab cannot use.
fn sort_menu_entries(
    tab_opt: Option<&Tab>,
) -> impl Iterator<Item = (String, HeadingOptions, bool, bool)> {
    let time = if tab_opt.is_some_and(|tab| tab.location.is_trash()) {
        HeadingOptions::TrashedOn
    } else {
        HeadingOptions::Modified
    };
    [
        (fl!("sort-a-z"), HeadingOptions::Name, true),
        (fl!("sort-z-a"), HeadingOptions::Name, false),
        (fl!("sort-newest-first"), time, false),
        (fl!("sort-oldest-first"), time, true),
        (fl!("sort-smallest-to-largest"), HeadingOptions::Size, true),
        (fl!("sort-largest-to-smallest"), HeadingOptions::Size, false),
        (fl!("sort-type-a-z"), HeadingOptions::Type, true),
        (fl!("sort-type-z-a"), HeadingOptions::Type, false),
        (fl!("sort-newest-created"), HeadingOptions::Created, false),
        (fl!("sort-oldest-created"), HeadingOptions::Created, true),
        (fl!("sort-owner-a-z"), HeadingOptions::Owner, true),
        (fl!("sort-owner-z-a"), HeadingOptions::Owner, false),
        (
            fl!("sort-permissions-ascending"),
            HeadingOptions::Permissions,
            true,
        ),
        (
            fl!("sort-permissions-descending"),
            HeadingOptions::Permissions,
            false,
        ),
        (fl!("sort-extension-a-z"), HeadingOptions::Extension, true),
        (fl!("sort-extension-z-a"), HeadingOptions::Extension, false),
    ]
    .into_iter()
    .map(move |(label, sort, ascending)| {
        let enabled = tab_opt.map_or_else(
            || ColumnConfig::DEFAULT.shows(sort),
            |tab| tab.can_sort_by(sort),
        );
        (label, sort, ascending, enabled)
    })
}

/// A menu action dispatched to the tab the menu was opened on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TabAction(pub Action);

impl MenuAction for TabAction {
    type Message = tab::Message;

    fn message(&self) -> tab::Message {
        tab::Message::ContextAction(self.0)
    }
}

pub fn context_menu(
    tab: &Tab,
    key_binds: &HashMap<KeyBind, Action>,
    modifiers: &Modifiers,
    clipboard_paste_available: bool,
    context_actions: &[ContextActionPreset],
    templates: &Templates,
) -> Vec<menu::Tree<tab::Message>> {
    let menu_item =
        |label: String, action: Action| menu::Item::Button(label, None, TabAction(action));
    let menu_item_disabled =
        |label: String, action: Action| menu::Item::ButtonDisabled(label, None, TabAction(action));

    let can_paste = clipboard_paste_available && tab.location.supports_paste();

    let (sort_name, sort_direction, _) = tab.sort_options();
    let sort_item = |(label, variant): (String, HeadingOptions)| {
        let entry = menu::Entry::new(label, TabAction(Action::ToggleSort(variant)));
        menu::Item::Entry(if sort_name == variant {
            entry.icon(
                widget::icon::from_name(sort_icon(sort_direction))
                    .size(14)
                    .handle(),
            )
        } else {
            entry.reserve_icon()
        })
    };
    let sort_items = |trash: bool| {
        sort_entries(trash)
            .into_iter()
            .filter(|&(_, column)| tab.can_sort_by(column))
            .map(sort_item)
    };
    let group_by_folder = || {
        tab.groups_offered()
            .then(|| menu::Item::Folder(fl!("group-by"), group_by_items(Some(tab), TabAction)))
    };

    let mut selected_dir = 0;
    let mut selected = 0;
    let mut selected_mount_point = 0;
    let mut any_trash_item = false;
    if let Some(items) = tab.items_opt() {
        for item in items {
            if item.state.selected {
                selected += 1;
                if item.metadata.is_dir() {
                    selected_mount_point += i32::from(item.is_mount_point);
                    selected_dir += 1;
                }
                if matches!(&item.metadata, ItemMetadata::Trash { .. }) {
                    any_trash_item = true;
                }
            }
        }
    }
    let in_folder = tab.location.path_opt().is_some();
    let context_action_items = |selected: usize, selected_dir: usize| {
        context_actions
            .iter()
            .enumerate()
            .filter(|(_, action)| action.matches_selection(selected, selected_dir, in_folder))
            .map(|(i, action)| menu_item(action.name.clone(), Action::RunContextAction(i)))
            .collect::<Vec<_>>()
    };
    let offers = tab.offers();
    let launcher = offers.and_then(|offers| offers.launcher.as_ref());

    let mut children: Vec<menu::Item<TabAction, String>> = Vec::new();
    match (&tab.mode, &tab.location) {
        (
            tab::Mode::App,
            Location::Path(..)
            | Location::Search(SearchLocation::Path(..), ..)
            | Location::Search(SearchLocation::Recents, ..)
            | Location::Recents
            | Location::Network(_, _, Some(_)),
        ) => {
            if let Some(launcher) = launcher {
                children.push(menu_item(fl!("open"), Action::Open));
                #[cfg(feature = "desktop")]
                children.extend(
                    launcher
                        .desktop_actions
                        .iter()
                        .enumerate()
                        .map(|(i, action)| {
                            menu_item(action.name.clone(), Action::ExecEntryAction(i))
                        }),
                );
                #[cfg(not(feature = "desktop"))]
                let () = launcher;
                children.push(menu::Item::Divider);
                children.push(menu_item(fl!("rename"), Action::Rename));
                children.push(menu_item(fl!("cut"), Action::Cut));
                if modifiers.shift() && !modifiers.control() {
                    children.push(menu_item(fl!("copy-path"), Action::CopyPath));
                } else {
                    children.push(menu_item(fl!("copy"), Action::Copy));
                }
                // Should this simply bypass trash and remove the shortcut?
                children.push(menu_item(fl!("move-to-trash"), Action::Delete));
                let action_items = context_action_items(selected, selected_dir);
                if !action_items.is_empty() {
                    children.push(menu::Item::Divider);
                    children.extend(action_items);
                }
            } else if selected > 0 {
                if selected_dir == 1 && selected == 1 || selected_dir == 0 {
                    children.push(menu_item(fl!("open"), Action::Open));
                }
                if selected == 1 {
                    children.push(menu_item(fl!("menu-open-with"), Action::OpenWith));
                    if selected_dir == 1 {
                        children.push(menu_item(fl!("open-in-terminal"), Action::OpenTerminal));
                    }
                }
                if tab.offers_item_location() {
                    children.push(menu_item(
                        fl!("open-item-location"),
                        Action::OpenItemLocation,
                    ));
                }
                // All selected items are directories
                if selected == selected_dir && matches!(tab.mode, tab::Mode::App) {
                    children.push(menu_item(fl!("open-in-new-tab"), Action::OpenInNewTab));
                    if selected_dir == 1 {
                        children.push(menu_item(
                            fl!("open-in-split-view"),
                            Action::SplitOpenOpposite,
                        ));
                    }
                    children.push(menu_item(
                        fl!("open-in-new-window"),
                        Action::OpenInNewWindow,
                    ));
                }
                let action_items = context_action_items(selected, selected_dir);
                if !action_items.is_empty() {
                    children.push(menu::Item::Divider);
                    children.extend(action_items);
                }
                children.push(menu::Item::Divider);
                if selected_mount_point == 0 {
                    children.push(menu_item(fl!("rename"), Action::Rename));
                    children.push(menu_item(fl!("cut"), Action::Cut));
                }
                if modifiers.shift() && !modifiers.control() {
                    children.push(menu_item(fl!("copy-path"), Action::CopyPath));
                } else {
                    children.push(menu_item(fl!("copy"), Action::Copy));
                }
                if selected_mount_point == 0 {
                    children.push(menu_item(fl!("move-to"), Action::MoveTo));
                }
                children.push(menu_item(fl!("copy-to"), Action::CopyTo));

                children.push(menu::Item::Divider);
                if offers.is_some_and(|offers| offers.extract) {
                    children.push(menu_item(fl!("extract-here"), Action::ExtractHere));
                    children.push(menu_item(fl!("extract-to"), Action::ExtractTo));
                }
                if offers.is_some_and(|offers| offers.verify) {
                    children.push(menu_item(fl!("verify-archive"), Action::VerifyArchive));
                }
                children.push(menu_item(fl!("compress"), Action::Compress));
                children.push(menu::Item::Divider);

                children.push(menu_item(fl!("show-details"), Action::Preview));
                if tab.can_calculate_folder_sizes(true) {
                    children.push(menu_item(
                        fl!("calculate-selected-folder-sizes"),
                        Action::CalculateSelectedFolderSizes,
                    ));
                }
                if tab.can_stop_folder_sizes() {
                    children.push(menu_item(fl!("stop-folder-sizes"), Action::StopFolderSizes));
                }
                if any_trash_item {
                    children.push(menu::Item::Divider);
                    children.push(menu_item(
                        fl!("restore-from-trash"),
                        Action::RestoreFromTrash,
                    ));
                    children.push(menu::Item::Divider);
                    children.push(menu_item(fl!("delete-permanently"), Action::Delete));
                } else {
                    if matches!(tab.mode, tab::Mode::App) {
                        children.push(menu::Item::Divider);
                        children.push(menu_item(fl!("add-to-sidebar"), Action::AddToSidebar));
                    }
                    children.push(menu::Item::Divider);
                    if tab.location.is_recents() {
                        children.push(menu_item(
                            fl!("remove-from-recents"),
                            Action::RemoveFromRecents,
                        ));
                        children.push(menu::Item::Divider);
                    }
                    if selected_mount_point == 0 {
                        if modifiers.shift() && !modifiers.control() {
                            children.push(menu_item(
                                fl!("delete-permanently"),
                                Action::PermanentlyDelete,
                            ));
                        } else {
                            children.push(menu_item(fl!("move-to-trash"), Action::Delete));
                        }
                    } else if selected == 1 {
                        children.push(menu_item(fl!("eject"), Action::Eject));
                    }
                }
            } else {
                if tab.location != Location::Recents {
                    children.push(menu_item(fl!("new-folder"), Action::NewFolder));
                    children.push(menu_item(fl!("new-file"), Action::NewFile));
                    children.extend(templates.menu_item(TabAction));
                    children.push(menu_item(fl!("open-in-terminal"), Action::OpenTerminal));
                    children.push(menu::Item::Divider);
                }

                if tab.mode.multiple() {
                    children.push(menu_item(fl!("select-all"), Action::SelectAll));
                }
                if can_paste {
                    children.push(menu_item(fl!("paste"), Action::Paste));
                } else {
                    children.push(menu_item_disabled(fl!("paste"), Action::Paste));
                }
                if tab.can_save_search() {
                    children.push(menu::Item::Divider);
                    children.push(menu_item(fl!("save-search"), Action::SaveSearch));
                }

                children.push(menu::Item::Divider);
                children.extend(sort_items(false));
                children.extend(group_by_folder());
                if tab.can_calculate_folder_sizes(false) {
                    children.push(menu::Item::Divider);
                    children.push(menu_item(
                        fl!("calculate-all-folder-sizes"),
                        Action::CalculateAllFolderSizes,
                    ));
                }
                if tab.can_stop_folder_sizes() {
                    children.push(menu_item(fl!("stop-folder-sizes"), Action::StopFolderSizes));
                }
            }
        }
        (
            tab::Mode::Dialog(dialog_kind),
            Location::Path(..)
            | Location::Search(SearchLocation::Path(..), ..)
            | Location::Search(SearchLocation::Recents, ..)
            | Location::Recents
            | Location::Network(_, _, Some(_)),
        ) => {
            if selected > 0 {
                if selected_dir == 1 && selected == 1 || selected_dir == 0 {
                    children.push(menu_item(fl!("open"), Action::Open));
                }
                if tab.offers_item_location() {
                    children.push(menu_item(
                        fl!("open-item-location"),
                        Action::OpenItemLocation,
                    ));
                }
                children.push(menu::Item::Divider);
                children.push(menu_item(fl!("show-details"), Action::Preview));
            } else {
                if dialog_kind.save() {
                    children.push(menu_item(fl!("new-folder"), Action::NewFolder));
                }
                if tab.mode.multiple() {
                    children.push(menu_item(fl!("select-all"), Action::SelectAll));
                }
                if !children.is_empty() {
                    children.push(menu::Item::Divider);
                }
                children.extend(sort_items(false));
                children.extend(group_by_folder());
            }
        }
        (_, Location::Network(..)) => {
            if selected > 0 {
                if selected_dir == 1 && selected == 1 || selected_dir == 0 {
                    children.push(menu_item(fl!("open"), Action::Open));
                }
            } else {
                if tab.mode.multiple() {
                    children.push(menu_item(fl!("select-all"), Action::SelectAll));
                }
                if !children.is_empty() {
                    children.push(menu::Item::Divider);
                }
                children.extend(sort_items(false));
                children.extend(group_by_folder());
            }
        }
        (_, Location::Trash | Location::Search(SearchLocation::Trash, ..)) => {
            if tab.mode.multiple() {
                children.push(menu_item(fl!("select-all"), Action::SelectAll));
            }
            if !children.is_empty() {
                children.push(menu::Item::Divider);
            }
            if selected > 0 {
                children.push(menu_item(fl!("show-details"), Action::Preview));
                children.push(menu::Item::Divider);
                children.push(menu_item(
                    fl!("restore-from-trash"),
                    Action::RestoreFromTrash,
                ));
                children.push(menu::Item::Divider);
                children.push(menu_item(fl!("delete-permanently"), Action::Delete));
            } else {
                children.extend(sort_items(true));
                children.extend(group_by_folder());
            }
        }
    }

    let key_binds: HashMap<KeyBind, TabAction> = key_binds
        .iter()
        .map(|(key_bind, action)| (key_bind.clone(), TabAction(*action)))
        .collect();
    menu::items(&key_binds, children)
}

pub fn dialog_menu(
    tab: &Tab,
    key_binds: &HashMap<KeyBind, Action>,
    show_details: bool,
) -> Element<'static, Message> {
    let (sort_name, sort_direction, _) = tab.sort_options();
    let mut sort_items: Vec<_> = sort_menu_entries(Some(tab))
        .filter_map(|(label, sort, dir, enabled)| {
            enabled.then_some(menu::Item::CheckBox(
                label,
                None,
                sort_name == sort && sort_direction == dir,
                Action::SetSort(sort, dir),
            ))
        })
        .collect();
    sort_items.extend([menu::Item::Divider, folders_first_item(Some(tab))]);
    let mut selected_gallery = 0;
    if let Some(items) = tab.items_opt() {
        for item in items {
            if item.state.selected && item.can_gallery() {
                selected_gallery += 1;
            }
        }
    }

    MenuBar::new(vec![
        menu::Tree::with_children(
            Element::from(
                widget::button::icon(widget::icon::from_name(match tab.config.view {
                    tab::View::Grid => "view-grid-symbolic",
                    tab::View::List => "view-list-symbolic",
                }))
                // This prevents the button from being shown as insensitive
                .on_press(Message::None)
                .padding(8),
            ),
            menu::items(
                key_binds,
                vec![
                    menu::Item::CheckBox(
                        fl!("grid-view"),
                        None,
                        matches!(tab.config.view, tab::View::Grid),
                        Action::TabViewGrid,
                    ),
                    menu::Item::CheckBox(
                        fl!("list-view"),
                        None,
                        matches!(tab.config.view, tab::View::List),
                        Action::TabViewList,
                    ),
                ],
            ),
        ),
        menu::Tree::with_children(
            Element::from(
                widget::button::icon(widget::icon::from_name(sort_icon(sort_direction)))
                    // This prevents the button from being shown as insensitive
                    .on_press(Message::None)
                    .padding(8),
            ),
            menu::items(key_binds, sort_items),
        ),
        menu::Tree::with_children(
            Element::from(
                widget::button::icon(widget::icon::from_name("view-more-symbolic"))
                    // This prevents the button from being shown as insensitive
                    .on_press(Message::None)
                    .padding(8),
            ),
            menu::items(
                key_binds,
                vec![
                    menu::Item::Button(fl!("zoom-in"), None, Action::ZoomIn),
                    menu::Item::Button(fl!("default-size"), None, Action::ZoomDefault),
                    menu::Item::Button(fl!("zoom-out"), None, Action::ZoomOut),
                    menu::Item::Divider,
                    menu::Item::CheckBox(
                        fl!("show-hidden-files"),
                        None,
                        tab.config.show_hidden,
                        Action::ToggleShowHidden,
                    ),
                    menu::Item::CheckBox(fl!("show-details"), None, show_details, Action::Preview),
                    menu::Item::Divider,
                    menu_button_optional(
                        fl!("gallery-preview"),
                        Action::Gallery,
                        selected_gallery > 0,
                    ),
                ],
            ),
        ),
    ])
    .item_height(ItemHeight::Dynamic(40))
    .item_width(ItemWidth::Uniform(360))
    .spacing(theme::spacing().space_xxxs.into())
    .into()
}

/// Whether folders precede files in the current sort order.
fn folders_first_item(tab_opt: Option<&Tab>) -> menu::Item<Action, String> {
    menu::Item::CheckBox(
        fl!("list-directories-first"),
        None,
        tab_opt.is_some_and(|tab| tab.config.folders_first),
        Action::ToggleFoldersFirst,
    )
}

/// The end of every sort menu: what arranges the items besides their order.
fn arrange_items(tab_opt: Option<&Tab>) -> [menu::Item<Action, String>; 3] {
    [
        menu::Item::Divider,
        menu::Item::Folder(fl!("group-by"), group_by_items(tab_opt, |action| action)),
        folders_first_item(tab_opt),
    ]
}

/// Sort entries stay in the same slots even when the focused tab cannot use them.
fn sort_menu_items(tab_opt: Option<&Tab>) -> Vec<menu::Item<Action, String>> {
    let sort_options = tab_opt.map(Tab::sort_options);
    sort_menu_entries(tab_opt)
        .map(|(label, sort, dir, enabled)| {
            let checked = sort_options
                .is_some_and(|(column, ascending, _)| column == sort && ascending == dir);
            menu::Item::Entry(
                menu::Entry::new(label, Action::SetSort(sort, dir))
                    .checked(checked)
                    .enabled(enabled),
            )
        })
        .chain(arrange_items(tab_opt))
        .collect()
}

/// An open libcosmic popup uses the previous menu's item positions in the current
/// widget tree. Keep the rows and submenu children in place when the tab changes.
fn view_menu_items(
    tab_opt: Option<&Tab>,
    config: &Config,
    split_view: bool,
    has_gallery_selection: bool,
) -> Vec<menu::Item<Action, String>> {
    let list_view = tab_opt.is_some_and(|tab| matches!(tab.config.view, tab::View::List));
    vec![
        menu::Item::CheckBox(
            fl!("grid-view"),
            None,
            tab_opt.is_some_and(|tab| matches!(tab.config.view, tab::View::Grid)),
            Action::TabViewGrid,
        ),
        menu::Item::CheckBox(fl!("list-view"), None, list_view, Action::TabViewList),
        menu::Item::Folder(
            fl!("columns"),
            column_items(
                &config.tab.columns,
                list_view && tab_opt.is_some_and(Tab::columns_customizable),
                |action| action,
            ),
        ),
        menu::Item::Divider,
        menu::Item::CheckBox(
            fl!("show-hidden-files"),
            None,
            tab_opt.is_some_and(|tab| tab.config.show_hidden),
            Action::ToggleShowHidden,
        ),
        menu::Item::Entry(
            menu::Entry::new(fl!("exact-sizes"), Action::ToggleExactSizes)
                .checked(tab_opt.is_some_and(|tab| tab.config.exact_sizes))
                .enabled(list_view),
        ),
        menu::Item::CheckBox(
            fl!("show-details"),
            None,
            config.show_details,
            Action::Preview,
        ),
        menu_button_optional(
            fl!("gallery-preview"),
            Action::Gallery,
            has_gallery_selection,
        ),
        menu::Item::Divider,
        menu::Item::CheckBox(fl!("split-view"), None, split_view, Action::SplitView),
        menu_button_optional(fl!("switch-pane"), Action::SplitFocusOther, split_view),
        menu_button_optional(fl!("swap-panes"), Action::SplitSwap, split_view),
        menu::Item::Divider,
        menu::Item::Button(fl!("zoom-in"), None, Action::ZoomIn),
        menu::Item::Button(fl!("default-size"), None, Action::ZoomDefault),
        menu::Item::Button(fl!("zoom-out"), None, Action::ZoomOut),
        menu::Item::Divider,
        menu::Item::Button(fl!("reload-folder"), None, Action::Reload),
    ]
}

/// Like the View menu, this keeps its rows in place when the tab changes.
fn tools_menu_items(
    tab_opt: Option<&Tab>,
    split_view: bool,
    split_compare: bool,
    tools: &[ContextActionPreset],
) -> Vec<menu::Item<Action, String>> {
    let mut items = custom_tool_items(tab_opt, tools);
    if !items.is_empty() {
        items.push(menu::Item::Divider);
    }
    items.extend([
        menu_button_optional(
            fl!("calculate-selected-folder-sizes"),
            Action::CalculateSelectedFolderSizes,
            tab_opt.is_some_and(|tab| tab.can_calculate_folder_sizes(true)),
        ),
        menu_button_optional(
            fl!("calculate-all-folder-sizes"),
            Action::CalculateAllFolderSizes,
            tab_opt.is_some_and(|tab| tab.can_calculate_folder_sizes(false)),
        ),
        menu_button_optional(
            fl!("stop-folder-sizes"),
            Action::StopFolderSizes,
            tab_opt.is_some_and(Tab::can_stop_folder_sizes),
        ),
        menu::Item::Divider,
        menu::Item::Entry(
            menu::Entry::new(fl!("compare-folders"), Action::SplitCompare)
                .checked(split_compare)
                .enabled(split_view),
        ),
        menu_button_optional(
            fl!("compare-contents"),
            Action::SplitCompareContents,
            split_view,
        ),
        menu_button_optional(
            fl!("select-changed"),
            Action::SplitSelectChanged,
            split_view,
        ),
        menu_button_optional(
            fl!("sync-to-other-pane"),
            Action::SplitSyncPreview,
            split_view,
        ),
        menu::Item::Divider,
        menu::Item::Button(fl!("history"), None, Action::EditHistory),
        menu::Item::Button(fl!("menu-settings"), None, Action::Settings),
    ]);
    items
}

#[allow(clippy::too_many_arguments)]
pub fn menu_bar<'a>(
    core: &Core,
    id: widget::Id,
    tab_opt: Option<&Tab>,
    config: &Config,
    modifiers: &Modifiers,
    key_binds: &HashMap<KeyBind, Action>,
    clipboard_paste_available: bool,
    templates: &Templates,
    split_view: bool,
    split_compare: bool,
) -> Element<'a, Message> {
    let in_trash = tab_opt.is_some_and(|tab| tab.location.is_trash());

    let mut selected_dir = 0;
    let mut selected = 0;
    let mut selected_gallery = 0;
    if let Some(items) = tab_opt.and_then(|tab| tab.items_opt()) {
        for item in items {
            if item.state.selected {
                selected += 1;
                if item.metadata.is_dir() {
                    selected_dir += 1;
                }
                if item.can_gallery() {
                    selected_gallery += 1;
                }
            }
        }
    }

    let can_paste =
        clipboard_paste_available && tab_opt.is_some_and(|tab| tab.location.supports_paste());

    let (delete_item, delete_item_action) = if in_trash {
        (fl!("delete-permanently"), Action::Delete)
    } else if modifiers.shift() {
        (fl!("delete-permanently"), Action::PermanentlyDelete)
    } else {
        (fl!("move-to-trash"), Action::Delete)
    };

    responsive_menu_bar()
        .item_height(ItemHeight::Dynamic(40))
        .item_width(ItemWidth::Uniform(360))
        .spacing(theme::spacing().space_xxxs.into())
        .into_element(
            core,
            key_binds,
            id,
            Message::MenuBarSurface,
            vec![
                (
                    fl!("file"),
                    [
                        menu::Item::Button(fl!("new-tab"), None, Action::TabNew),
                        menu::Item::Button(fl!("new-window"), None, Action::WindowNew),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("new-folder"), None, Action::NewFolder),
                        menu::Item::Button(fl!("new-file"), None, Action::NewFile),
                    ]
                    .into_iter()
                    .chain(templates.menu_item(|action| action))
                    .chain([
                        menu::Item::Divider,
                        menu_button_optional(
                            fl!("open"),
                            Action::Open,
                            (selected > 0 && selected_dir == 0)
                                || (selected_dir == 1 && selected == 1),
                        ),
                        menu_button_optional(
                            fl!("menu-open-with"),
                            Action::OpenWith,
                            selected == 1,
                        ),
                        menu::Item::Button(
                            fl!("open-in-split-view"),
                            None,
                            Action::SplitOpenOpposite,
                        ),
                        menu_button_optional(
                            fl!("open-item-location"),
                            Action::OpenItemLocation,
                            selected > 0 && tab_opt.is_some_and(Tab::offers_item_location),
                        ),
                        menu::Item::Divider,
                        menu_button_optional(fl!("rename"), Action::Rename, selected > 0),
                        menu::Item::Divider,
                        menu_button_optional(
                            fl!("add-to-sidebar"),
                            Action::AddToSidebar,
                            selected > 0,
                        ),
                        menu_button_optional(
                            fl!("save-search"),
                            Action::SaveSearch,
                            tab_opt.is_some_and(Tab::can_save_search),
                        ),
                        menu::Item::Divider,
                        menu_button_optional(
                            fl!("restore-from-trash"),
                            Action::RestoreFromTrash,
                            selected > 0 && in_trash,
                        ),
                        menu_button_optional(delete_item, delete_item_action, selected > 0),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("close-tab"), None, Action::TabClose),
                        menu::Item::Button(fl!("quit"), None, Action::WindowClose),
                    ])
                    .collect(),
                ),
                (
                    (fl!("edit")),
                    vec![
                        menu_button_optional(fl!("cut"), Action::Cut, selected > 0),
                        menu_button_optional(fl!("copy"), Action::Copy, selected > 0),
                        menu_button_optional(fl!("copy-path"), Action::CopyPath, selected > 0),
                        menu_button_optional(fl!("paste"), Action::Paste, can_paste),
                        menu::Item::Divider,
                        menu_button_optional(fl!("move-to"), Action::MoveTo, selected > 0),
                        menu_button_optional(fl!("copy-to"), Action::CopyTo, selected > 0),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("select-all"), None, Action::SelectAll),
                    ],
                ),
                (
                    fl!("view"),
                    view_menu_items(tab_opt, config, split_view, selected_gallery > 0),
                ),
                (fl!("sort"), sort_menu_items(tab_opt)),
                (
                    fl!("tools"),
                    tools_menu_items(tab_opt, split_view, split_compare, &config.context_actions),
                ),
                (
                    fl!("help"),
                    vec![menu::Item::Button(fl!("menu-about"), None, Action::About)],
                ),
            ],
        )
}

/// Every configured tool in its own slot, also those that cannot run on the selection.
fn custom_tool_items(
    tab_opt: Option<&Tab>,
    tools: &[ContextActionPreset],
) -> Vec<menu::Item<Action, String>> {
    let selected: Vec<_> = tab_opt
        .and_then(Tab::items_opt)
        .into_iter()
        .flatten()
        .filter(|item| item.state.selected)
        .collect();
    let selected_dir = selected
        .iter()
        .filter(|item| item.metadata.is_dir())
        .count();
    let in_folder = tab_opt.is_some_and(|tab| tab.location.path_opt().is_some());
    // Shares that are not mounted have no path to pass on
    let runnable = tab_opt.is_some_and(|tab| !tab.location.is_trash())
        && selected.iter().all(|item| item.path_opt().is_some());
    tools
        .iter()
        .enumerate()
        .map(|(i, tool)| {
            menu_button_optional(
                tool.name.clone(),
                Action::RunContextAction(i),
                runnable && tool.matches_selection(selected.len(), selected_dir, in_folder),
            )
        })
        .collect()
}

/// Each column once, in fixed slots: choosing the one in effect reverses it.
fn quick_sort_items(tab_opt: Option<&Tab>) -> Vec<menu::Item<Action, String>> {
    let sortable = tab_opt.filter(|tab| !matches!(tab.location, Location::Search(..)));
    let trash = tab_opt.is_some_and(|tab| tab.location.is_trash());
    let current = tab_opt.map(Tab::sort_options);
    let mut items: Vec<_> = sort_entries(trash)
        .into_iter()
        .map(|(label, column)| {
            let entry = menu::Entry::new(label, Action::ToggleSort(column))
                .enabled(sortable.is_some_and(|tab| tab.can_sort_by(column)));
            menu::Item::Entry(match current {
                Some((sorted, ascending, _)) if sorted == column => entry.icon(
                    widget::icon::from_name(sort_icon(ascending))
                        .size(14)
                        .handle(),
                ),
                _ => entry.reserve_icon(),
            })
        })
        .collect();
    items.extend(arrange_items(tab_opt));
    items
}

const fn sort_icon(ascending: bool) -> &'static str {
    if ascending {
        "view-sort-ascending-symbolic"
    } else {
        "view-sort-descending-symbolic"
    }
}

/// `label` with the shortcut of `action`, if it has one.
fn label_with_shortcut(
    label: String,
    action: Action,
    key_binds: &HashMap<KeyBind, Action>,
) -> String {
    match key_binds.iter().find(|(_, bound)| **bound == action) {
        Some((key_bind, _)) => format!("{label} ({key_bind})"),
        None => label,
    }
}

/// An icon button that is filled while `on`. The `selected` state of libcosmic's own icon
/// button changes neither its icon nor its background.
fn toggle_class(on: bool) -> theme::Button {
    if !on {
        return theme::Button::Icon;
    }
    let filled = |theme: &cosmic::Theme, mut style: widget::button::Style| {
        let cosmic = theme.cosmic();
        let color = cosmic::iced::Color::from(cosmic.icon_button.selected_state_color());
        style.background = Some(color.into());
        style.icon_color = Some(cosmic.accent_text_color().into());
        style
    };
    theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            filled(theme, theme.active(focused, true, &theme::Button::Icon))
        }),
        disabled: Box::new(|theme| theme.disabled(&theme::Button::Icon)),
        hovered: Box::new(move |focused, theme| {
            filled(theme, theme.hovered(focused, true, &theme::Button::Icon))
        }),
        pressed: Box::new(move |focused, theme| {
            filled(theme, theme.pressed(focused, true, &theme::Button::Icon))
        }),
    }
}

/// Header buttons for the view, the sorting and the split of the focused tab.
pub fn quick_access<'a>(
    window_id: Option<window::Id>,
    condensed: bool,
    tab_opt: Option<&Tab>,
    key_binds: &HashMap<KeyBind, Action>,
    split_view: bool,
) -> Element<'a, Message> {
    let toggle = |icon: &'static str, label: String, action: Action, on: bool| {
        widget::tooltip(
            widget::button::icon(widget::icon::from_name(icon))
                .on_press(MenuAction::message(&action))
                .padding(8)
                .class(toggle_class(on)),
            widget::text(label_with_shortcut(label, action, key_binds)),
            Position::Bottom,
        )
    };
    let view = tab_opt.map(|tab| tab.config.view);
    let ascending = tab_opt.is_none_or(|tab| tab.sort_options().1);
    let sort = menu::bar(vec![menu::Tree::with_children(
        Element::from(
            widget::button::icon(widget::icon::from_name(sort_icon(ascending)))
                // Without a message the button would be drawn disabled
                .on_press(Message::None)
                .padding(8),
        ),
        menu::items(key_binds, quick_sort_items(tab_opt)),
    )])
    .item_height(ItemHeight::Dynamic(40))
    .item_width(ItemWidth::Uniform(300))
    .on_surface_action(Message::Surface)
    .window_id_maybe(window_id);

    let mut row = widget::row::with_capacity(4)
        .spacing(theme::spacing().space_xxxs)
        .push(toggle(
            "view-grid-symbolic",
            fl!("grid-view"),
            Action::TabViewGrid,
            view == Some(tab::View::Grid),
        ))
        .push(toggle(
            "view-list-symbolic",
            fl!("list-view"),
            Action::TabViewList,
            view == Some(tab::View::List),
        ))
        // Beside the button, where it does not cover the open menu
        .push(widget::tooltip(
            sort,
            widget::text(fl!("sort")),
            Position::Left,
        ));
    // Two panes have no room in a condensed window, so its header saves the space
    if !condensed || split_view {
        row = row.push(toggle(
            "view-dual-symbolic",
            fl!("split-view"),
            Action::SplitView,
            split_view,
        ));
    }
    row.into()
}

pub fn location_context_menu(ancestor_index: usize) -> Vec<menu::Tree<tab::Message>> {
    menu::items(
        &HashMap::new(),
        vec![
            menu::Item::Button(
                fl!("open-in-new-tab"),
                None,
                LocationMenuAction::OpenInNewTab(ancestor_index),
            ),
            menu::Item::Button(
                fl!("open-in-new-window"),
                None,
                LocationMenuAction::OpenInNewWindow(ancestor_index),
            ),
            menu::Item::Divider,
            menu::Item::Button(
                fl!("show-details"),
                None,
                LocationMenuAction::Preview(ancestor_index),
            ),
            menu::Item::Divider,
            menu::Item::Button(
                fl!("add-to-sidebar"),
                None,
                LocationMenuAction::AddToSidebar(ancestor_index),
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{TabConfig, ThumbCfg};

    fn sort_columns(config: TabConfig) -> Vec<(HeadingOptions, bool)> {
        let tab = Tab::new(
            Location::Path(std::env::temp_dir()),
            config,
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        sort_menu_entries(Some(&tab))
            .filter_map(|(_, column, ascending, enabled)| enabled.then_some((column, ascending)))
            .collect()
    }

    #[test]
    fn sort_menu_follows_the_shown_columns() {
        use HeadingOptions::{Created, Extension, Modified, Name, Owner, Permissions, Size, Type};

        let mut config = TabConfig::default();
        let defaults = [
            (Name, true),
            (Name, false),
            (Modified, false),
            (Modified, true),
            (Size, true),
            (Size, false),
        ];
        assert_eq!(sort_columns(config), defaults);

        config.columns.toggle(Type);
        config.columns.toggle(Created);
        assert_eq!(
            sort_columns(config)[6..],
            [
                (Type, true),
                (Type, false),
                (Created, false),
                (Created, true)
            ]
        );

        for column in [Owner, Permissions, Extension] {
            config.columns.toggle(column);
            assert_eq!(
                sort_columns(config)[10..],
                [(column, true), (column, false)]
            );
            config.columns.toggle(column);
        }

        config.columns.toggle(Modified);
        config.columns.toggle(Size);
        config.columns.toggle(Type);
        config.columns.toggle(Created);
        assert_eq!(sort_columns(config), [(Name, true), (Name, false)]);

        // Icon view has no columns, so hiding them there offers the same sorts as before
        config.view = tab::View::Grid;
        assert_eq!(sort_columns(config), defaults);
    }

    /// Widget slots shared with an already open menu, including each submenu's slots.
    #[derive(Debug, PartialEq, Eq)]
    enum MenuSlot {
        Button,
        Entry,
        CheckBox,
        Divider,
        Folder(Vec<Self>),
    }

    fn menu_slots(items: Vec<menu::Item<Action, String>>) -> Vec<MenuSlot> {
        items
            .into_iter()
            .map(|item| match item {
                menu::Item::Button(..) | menu::Item::ButtonDisabled(..) => MenuSlot::Button,
                menu::Item::Entry(..) => MenuSlot::Entry,
                menu::Item::CheckBox(..) => MenuSlot::CheckBox,
                menu::Item::Divider => MenuSlot::Divider,
                menu::Item::Folder(_, children) => MenuSlot::Folder(menu_slots(children)),
            })
            .collect()
    }

    #[test]
    fn menus_keep_the_same_widget_slots_when_focus_changes() {
        let config = Config::default();
        let local = menu_tab(None);
        let view = menu_slots(view_menu_items(Some(&local), &config, true, true));
        let sort = menu_slots(sort_menu_items(Some(&local)));
        let quick_sort = menu_slots(quick_sort_items(Some(&local)));
        let tools = menu_slots(tools_menu_items(Some(&local), true, true, &[]));

        let mut network = menu_tab(None);
        network.location = Location::Network("sftp://example.invalid/".into(), "SSH".into(), None);
        let mut grid = menu_tab(None);
        grid.config.view = tab::View::Grid;
        let mut trash = menu_tab(Some(GroupBy::Modified));
        trash.location = Location::Trash;
        let mut hidden_size = menu_tab(None);
        hidden_size.config.columns.toggle(HeadingOptions::Size);

        assert!(local.folder_sizes_offered());
        for unavailable in [&network, &grid, &trash, &hidden_size] {
            assert!(!unavailable.folder_sizes_offered());
        }
        for tab in [
            Some(&network),
            Some(&grid),
            Some(&trash),
            Some(&hidden_size),
            None,
        ] {
            assert_eq!(menu_slots(view_menu_items(tab, &config, true, false)), view);
            assert_eq!(menu_slots(sort_menu_items(tab)), sort);
            assert_eq!(menu_slots(quick_sort_items(tab)), quick_sort);
            assert_eq!(menu_slots(tools_menu_items(tab, false, false, &[])), tools);
        }
        assert_eq!(
            menu_slots(view_menu_items(Some(&local), &config, false, false)),
            view
        );
    }

    #[test]
    fn tools_stay_in_their_slots_and_are_off_in_the_trash() {
        let tools = ["true", "true %d", "true %f"].map(|step| ContextActionPreset {
            steps: vec![step.to_string()],
            ..Default::default()
        });
        let enabled = |tab: Option<&Tab>| -> Vec<bool> {
            custom_tool_items(tab, &tools)
                .iter()
                .map(|item| matches!(item, menu::Item::Button(..)))
                .collect()
        };
        let mut tab = menu_tab(None);
        assert_eq!(enabled(Some(&tab)), [true, true, false]);
        tab.location = Location::Recents;
        assert_eq!(enabled(Some(&tab)), [true, false, false]);
        tab.location = Location::Trash;
        assert_eq!(enabled(Some(&tab)), [false; 3]);
        assert_eq!(enabled(None), [false; 3]);
    }

    // The menu bar's labels cannot be searched for either, so "View", "Columns" and the
    // column entries are reached by position, as shown in the saved render.
    #[test]
    fn view_menu_offers_the_optional_columns() {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;

        let tab = Tab::new(
            Location::Path(std::env::temp_dir()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let core = Core::default();
        let config = Config::default();
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        for (row, column) in (0u8..).zip(OPTIONAL_COLUMNS) {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(900.0, 700.0),
                menu_bar(
                    &core,
                    new_menu_bar_id(),
                    Some(&tab),
                    &config,
                    &modifiers,
                    &key_binds,
                    false,
                    &crate::templates::NO_TEMPLATES,
                    false,
                    false,
                ),
            );
            let view = Point::new(130.0, 14.0);
            ui.point_at(view);
            let _ = ui.simulate([moved(view)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(view)]);

            let columns = Point::new(160.0, 119.0);
            ui.point_at(columns);
            let _ = ui.simulate([moved(columns)]);
            let _ = ui.simulate([moved(columns)]);
            if row == 0
                && let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR")
            {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the View menu")
                    .matches_image(std::path::PathBuf::from(dir).join("view-menu-columns.png"))
                    .expect("write the View menu render");
            }

            // Into the submenu, which opens right of the 360 px wide menu
            let entry = Point::new(530.0, 119.0 + 36.0 * f32::from(row));
            ui.point_at(entry);
            let _ = ui.simulate([moved(Point::new(530.0, 119.0))]);
            let _ = ui.simulate([moved(entry)]);
            let _ = ui.simulate(iced_test::simulator::click());

            let toggled: Vec<_> = ui
                .into_messages()
                .filter_map(|message| match message {
                    Message::ToggleColumn(column) => Some(column),
                    _ => None,
                })
                .collect();
            assert_eq!(toggled, [column], "submenu row {row}");
        }
    }

    fn menu_tab(group_by: Option<GroupBy>) -> Tab {
        let mut tab = Tab::new(
            Location::Path(std::env::temp_dir()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.group_by_opt = group_by;
        tab
    }

    #[test]
    fn group_by_offers_four_choices_and_checks_the_one_in_effect() {
        let entry = |label: String, checked, group_by| (label, checked, group_by);
        assert_eq!(
            group_by_entries(Some(&menu_tab(None))).collect::<Vec<_>>(),
            [
                entry(fl!("group-by-none"), true, GroupBy::None),
                entry(fl!("group-by-modified"), false, GroupBy::Modified),
                entry(fl!("group-by-kind"), false, GroupBy::Kind),
                entry(fl!("group-by-size"), false, GroupBy::Size),
            ]
        );
        let checked: Vec<_> = group_by_entries(Some(&menu_tab(Some(GroupBy::Kind))))
            .filter(|(_, checked, _)| *checked)
            .map(|(.., group_by)| group_by)
            .collect();
        assert_eq!(checked, [GroupBy::Kind]);

        // Trash has dates of deletion
        let mut trash = menu_tab(None);
        trash.location = Location::Trash;
        assert_eq!(
            group_by_entries(Some(&trash)).nth(1).unwrap().0,
            fl!("group-by-trashed")
        );
    }

    /// Clicks into the "Group by" submenu of a menu that is open: `parent` is its entry,
    /// and the submenu lists its choices 36 px apart from there, at `x`.
    fn choose_in_submenu<M: Clone>(
        ui: &mut iced_test::Simulator<'_, M, cosmic::Theme, cosmic::Renderer>,
        parent: cosmic::iced::Point,
        x: f32,
        row: u8,
        render: Option<&str>,
    ) {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });

        ui.point_at(parent);
        let _ = ui.simulate([moved(parent)]);
        let _ = ui.simulate([moved(parent)]);
        if let Some(name) = render
            && let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR")
        {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the menu")
                .matches_image(std::path::PathBuf::from(dir).join(format!("{name}.png")))
                .expect("write the menu render");
        }
        let entry = Point::new(x, parent.y + 36.0 * f32::from(row));
        ui.point_at(entry);
        let _ = ui.simulate([moved(Point::new(x, parent.y))]);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());
    }

    #[test]
    fn sort_menu_offers_group_by() {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;

        let tab = menu_tab(None);
        let core = Core::default();
        let config = Config::default();
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        for (row, group_by) in (0u8..).zip(GroupBy::ALL) {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(900.0, 900.0),
                menu_bar(
                    &core,
                    new_menu_bar_id(),
                    Some(&tab),
                    &config,
                    &modifiers,
                    &key_binds,
                    false,
                    &crate::templates::NO_TEMPLATES,
                    false,
                    false,
                ),
            );
            let sort = Point::new(SORT_X, 14.0);
            ui.point_at(sort);
            let _ = ui.simulate([moved(sort)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(sort)]);

            // The entry below the 16 orders
            let render = (row == 0).then_some("sort-menu-group-by");
            choose_in_submenu(&mut ui, Point::new(210.0, 623.0), 590.0, row, render);
            let chosen: Vec<_> = ui
                .into_messages()
                .filter_map(|message| match message {
                    Message::TabMessage(None, tab::Message::SetGroupBy(group_by)) => Some(group_by),
                    _ => None,
                })
                .collect();
            assert_eq!(chosen, [group_by], "submenu row {row}");
        }
    }

    // Reached by position like the View menu; the saved render shows the entry and its shortcut.
    #[test]
    fn file_menu_offers_open_item_location_for_search_results() -> std::io::Result<()> {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;

        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("report.txt"), "report")?;
        let core = Core::default();
        let config = Config::default();
        let key_binds = crate::key_bind::key_binds(&tab::Mode::App);
        let modifiers = Modifiers::empty();
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        let search = Location::Search(
            SearchLocation::Path(dir.path().to_owned()),
            "report".to_string(),
            false,
            std::time::Instant::now(),
        );
        for (location, offered) in [
            (search, true),
            (Location::Path(dir.path().to_owned()), false),
        ] {
            let mut tab = Tab::new(
                location,
                TabConfig::default(),
                ThumbCfg::default(),
                None,
                widget::Id::unique(),
                None,
            );
            tab.set_items(vec![
                crate::item::item_from_path(
                    dir.path().join("report.txt"),
                    crate::config::IconSizes::default(),
                )
                .map_err(std::io::Error::other)?,
            ]);
            tab.select_name("report.txt");
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(900.0, 800.0),
                menu_bar(
                    &core,
                    new_menu_bar_id(),
                    Some(&tab),
                    &config,
                    &modifiers,
                    &key_binds,
                    false,
                    &crate::templates::NO_TEMPLATES,
                    false,
                    false,
                ),
            );
            let file = Point::new(25.0, 14.0);
            ui.point_at(file);
            let _ = ui.simulate([moved(file)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(file)]);

            // Below New tab, New window, New folder, New file, Open, Open with and Open in split view
            let entry = Point::new(60.0, 303.0);
            ui.point_at(entry);
            let _ = ui.simulate([moved(entry)]);
            let _ = ui.simulate([moved(entry)]);
            if offered && let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the File menu")
                    .matches_image(
                        std::path::PathBuf::from(dir).join("file-menu-open-item-location.png"),
                    )
                    .expect("write the File menu render");
            }
            let _ = ui.simulate(iced_test::simulator::click());

            let chosen = ui
                .into_messages()
                .filter(|message| matches!(message, Message::OpenItemLocation(None)))
                .count();
            assert_eq!(chosen, usize::from(offered), "offered: {offered}");
        }
        Ok(())
    }

    const VIEW_X: f32 = 130.0;
    const SORT_X: f32 = 180.0;
    const TOOLS_X: f32 = 235.0;
    const HELP_X: f32 = 290.0;
    const FIRST_ROW_Y: f32 = 47.0;

    // As above, the entries are reached by position; the saved render shows them.
    #[test]
    fn tools_menu_offers_to_calculate_folder_sizes() -> std::io::Result<()> {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;

        let dir = tempfile::tempdir()?;
        std::fs::create_dir(dir.path().join("folder"))?;
        let mut tab = Tab::new(
            Location::Path(dir.path().to_owned()),
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        let items = tab.location.scan(crate::config::IconSizes::default()).1;
        tab.set_items(items);
        tab.select_name("folder");
        let core = Core::default();
        let config = Config::default();
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        let expected = [
            tab::Message::CalculateSelectedFolderSizes,
            tab::Message::CalculateAllFolderSizes,
        ];
        for (row, expected) in (0u8..).zip(expected) {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(900.0, 700.0),
                menu_bar(
                    &core,
                    new_menu_bar_id(),
                    Some(&tab),
                    &config,
                    &modifiers,
                    &key_binds,
                    false,
                    &crate::templates::NO_TEMPLATES,
                    false,
                    false,
                ),
            );
            let tools = Point::new(TOOLS_X, 14.0);
            ui.point_at(tools);
            let _ = ui.simulate([moved(tools)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(tools)]);

            let entry = Point::new(260.0, FIRST_ROW_Y + 36.0 * f32::from(row));
            ui.point_at(entry);
            let _ = ui.simulate([moved(entry)]);
            if row == 0
                && let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR")
            {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the Tools menu")
                    .matches_image(
                        std::path::PathBuf::from(dir).join("tools-menu-folder-sizes.png"),
                    )
                    .expect("write the Tools menu render");
            }
            let _ = ui.simulate(iced_test::simulator::click());

            let chosen: Vec<_> = ui
                .into_messages()
                .filter_map(|message| match message {
                    Message::TabMessage(None, message) => Some(format!("{message:?}")),
                    _ => None,
                })
                .collect();
            assert_eq!(chosen, [format!("{expected:?}")], "row {row}");
        }

        // Below them: stop, which needs something to stop; and the bytes option of View
        for (menu_x, row, busy, render) in [
            (TOOLS_X, 2u8, false, "tools-menu-idle"),
            (TOOLS_X, 2, true, "tools-menu-counting"),
            (VIEW_X, 4, true, "view-menu-bytes"),
        ] {
            if busy {
                tab.update(tab::Message::CalculateAllFolderSizes, Modifiers::empty());
            }
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(900.0, 800.0),
                menu_bar(
                    &core,
                    new_menu_bar_id(),
                    Some(&tab),
                    &config,
                    &modifiers,
                    &key_binds,
                    false,
                    &crate::templates::NO_TEMPLATES,
                    false,
                    false,
                ),
            );
            let root = Point::new(menu_x, 14.0);
            ui.point_at(root);
            let _ = ui.simulate([moved(root)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(root)]);

            let entry = Point::new(menu_x + 30.0, FIRST_ROW_Y + 36.0 * f32::from(row));
            ui.point_at(entry);
            let _ = ui.simulate([moved(entry)]);
            if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the menu")
                    .matches_image(std::path::PathBuf::from(dir).join(format!("{render}.png")))
                    .expect("write the menu render");
            }
            let _ = ui.simulate(iced_test::simulator::click());

            let chosen: Vec<_> = ui
                .into_messages()
                .filter_map(|message| match message {
                    Message::TabMessage(None, message) => Some(format!("{message:?}")),
                    Message::ToggleExactSizes => Some("ToggleExactSizes".into()),
                    _ => None,
                })
                .collect();
            let expected: &[&str] = match (row, busy) {
                (2, true) => &["StopFolderSizes"],
                (4, _) => &["ToggleExactSizes"],
                _ => &[],
            };
            assert_eq!(chosen, expected, "{render}");
        }
        Ok(())
    }

    /// The messages of a click on the entry at `y` of the menu whose title is at `menu_x`.
    fn choose_in_menu(
        tab: &Tab,
        modifiers: Modifiers,
        menu_x: f32,
        y: f32,
        render: &str,
    ) -> Vec<Message> {
        use cosmic::iced::Point;
        use cosmic::iced::mouse::Event as MouseEvent;

        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        let key_binds = crate::key_bind::key_binds(&tab::Mode::App);
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(900.0, 800.0),
            menu_bar(
                &Core::default(),
                new_menu_bar_id(),
                Some(tab),
                &Config::default(),
                &modifiers,
                &key_binds,
                false,
                &crate::templates::NO_TEMPLATES,
                true,
                false,
            ),
        );
        let root = Point::new(menu_x, 14.0);
        ui.point_at(root);
        let _ = ui.simulate([moved(root)]);
        let _ = ui.simulate(iced_test::simulator::click());
        let _ = ui.simulate([moved(root)]);
        let entry = Point::new(menu_x + 30.0, y);
        ui.point_at(entry);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate([moved(entry)]);
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the menu")
                .matches_image(std::path::PathBuf::from(dir).join(format!("{render}.png")))
                .expect("write the menu render");
        }
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().collect()
    }

    #[test]
    fn tools_and_help_open_the_pages_of_the_application() {
        use crate::app::ContextPage;

        let tab = menu_tab(None);
        for (menu_x, y, page, render) in [
            (
                TOOLS_X,
                307.0,
                ContextPage::EditHistory,
                "tools-menu-history",
            ),
            (TOOLS_X, 343.0, ContextPage::Settings, "tools-menu-settings"),
            (HELP_X, FIRST_ROW_Y, ContextPage::About, "help-menu-about"),
        ] {
            let opened: Vec<_> = choose_in_menu(&tab, Modifiers::empty(), menu_x, y, render)
                .into_iter()
                .filter_map(|message| match message {
                    Message::ToggleContextPage(page) => Some(page),
                    _ => None,
                })
                .collect();
            assert_eq!(opened, [page], "{render}");
        }
    }

    #[test]
    fn file_menu_deletes_permanently_only_while_shift_is_held() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("report.txt"), "report")?;
        let mut tab = menu_tab(None);
        tab.location = Location::Path(dir.path().to_owned());
        let items = tab.location.scan(crate::config::IconSizes::default()).1;
        tab.set_items(items);
        tab.select_name("report.txt");
        for (modifiers, permanently, render) in [
            (Modifiers::empty(), false, "file-menu-trash"),
            (Modifiers::SHIFT, true, "file-menu-delete-permanently"),
        ] {
            let chosen: Vec<_> = choose_in_menu(&tab, modifiers, 25.0, 499.0, render)
                .into_iter()
                .filter_map(|message| match message {
                    Message::Delete(None) => Some(false),
                    Message::PermanentlyDelete(None) => Some(true),
                    _ => None,
                })
                .collect();
            assert_eq!(chosen, [permanently], "{render}");
        }
        Ok(())
    }
}
