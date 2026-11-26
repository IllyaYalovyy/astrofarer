// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::Core;
use cosmic::iced::keyboard::Modifiers;
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::menu::{self, ItemHeight, ItemWidth, MenuBar};
use cosmic::widget::{self, responsive_menu_bar};
use cosmic::{Element, theme};
use i18n_embed::LanguageLoader;
use mime_guess::Mime;
use std::collections::HashMap;
use std::sync::LazyLock;

use crate::app::{Action, Message};
use crate::columns::{ColumnConfig, OPTIONAL_COLUMNS};
use crate::config::{Config, ContextActionPreset};
use crate::fl;
use crate::item::ItemMetadata;
use crate::location::{Location, SearchLocation};
use crate::tab::{self, HeadingOptions, LocationMenuAction, Tab};
use crate::trash::{Trash, TrashExt};

static MENU_ID: LazyLock<cosmic::widget::Id> =
    LazyLock::new(|| cosmic::widget::Id::new("responsive-menu"));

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
    action: impl Fn(Action) -> A,
) -> Vec<menu::Item<A, String>> {
    OPTIONAL_COLUMNS
        .into_iter()
        .map(|column| {
            menu::Item::CheckBox(
                column.to_string(),
                None,
                columns.shows(column),
                action(Action::ToggleColumn(column)),
            )
        })
        .collect()
}

/// Menu of the list view header.
pub fn column_context_menu(columns: &ColumnConfig) -> Vec<menu::Tree<tab::Message>> {
    menu::items(&HashMap::new(), column_items(columns, TabAction))
}

/// The context menu entries that sort by a column, for the columns offered here.
fn sort_entries(trash: bool) -> impl Iterator<Item = (String, HeadingOptions)> {
    let time = if trash {
        (fl!("sort-by-trashed"), HeadingOptions::TrashedOn)
    } else {
        (fl!("sort-by-modified"), HeadingOptions::Modified)
    };
    let mut entries = vec![
        (fl!("sort-by-name"), HeadingOptions::Name),
        time,
        (fl!("sort-by-size"), HeadingOptions::Size),
    ];
    if !trash {
        entries.push((fl!("sort-by-type"), HeadingOptions::Type));
        entries.push((fl!("sort-by-created"), HeadingOptions::Created));
    }
    entries.into_iter()
}

/// The entries of the Sort menu, without those for columns the tab does not offer.
fn sort_menu_entries(tab_opt: Option<&Tab>) -> Vec<(String, HeadingOptions, bool)> {
    let time = if tab_opt.is_some_and(|tab| tab.location.is_trash()) {
        HeadingOptions::TrashedOn
    } else {
        HeadingOptions::Modified
    };
    let mut entries = vec![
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
    ];
    entries.retain(|&(_, column, _)| {
        tab_opt.map_or_else(
            || !matches!(column, HeadingOptions::Type | HeadingOptions::Created),
            |tab| tab.can_sort_by(column),
        )
    });
    entries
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
) -> Vec<menu::Tree<tab::Message>> {
    let menu_item =
        |label: String, action: Action| menu::Item::Button(label, None, TabAction(action));
    let menu_item_disabled =
        |label: String, action: Action| menu::Item::ButtonDisabled(label, None, TabAction(action));

    // Allow paste when clipboard has data and we're in a location that supports it
    let can_paste = clipboard_paste_available && tab.location.supports_paste();

    let (sort_name, sort_direction, _) = tab.sort_options();
    let sort_item = |(label, variant): (String, HeadingOptions)| {
        let entry = menu::Entry::new(label, TabAction(Action::ToggleSort(variant)));
        menu::Item::Entry(if sort_name == variant {
            let icon_name = if sort_direction {
                "view-sort-ascending-symbolic"
            } else {
                "view-sort-descending-symbolic"
            };
            entry.icon(widget::icon::from_name(icon_name).size(14).handle())
        } else {
            entry.reserve_icon()
        })
    };
    let sort_items = |trash: bool| {
        sort_entries(trash)
            .filter(|&(_, column)| tab.can_sort_by(column))
            .map(sort_item)
    };

    let mut selected_dir = 0;
    let mut selected = 0;
    let mut selected_trash_only = false;
    let mut selected_desktop_entry = None;
    let mut selected_types: Vec<Mime> = vec![];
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
                match &item.location_opt {
                    Some(Location::Trash) | Some(Location::Search(SearchLocation::Trash, ..)) => {
                        selected_trash_only = true
                    }
                    Some(Location::Path(path))
                        if selected == 1
                            && path.extension().and_then(|s| s.to_str()) == Some("desktop") =>
                    {
                        selected_desktop_entry = Some(&**path);
                    }
                    _ => (),
                }
                if matches!(&item.metadata, ItemMetadata::Trash { .. }) {
                    any_trash_item = true;
                }
                selected_types.push(item.mime.clone());
            }
        }
    }
    selected_types.sort_unstable();
    selected_types.dedup();
    selected_trash_only = selected_trash_only && selected == 1;
    let context_action_items = |selected: usize, selected_dir: usize| {
        context_actions
            .iter()
            .enumerate()
            .filter(|(_, action)| action.matches_selection(selected, selected_dir))
            .map(|(i, action)| menu_item(action.name.clone(), Action::RunContextAction(i)))
            .collect::<Vec<_>>()
    };
    // Parse the desktop entry if it is the only selection
    #[cfg(feature = "desktop")]
    let selected_desktop_entry = selected_desktop_entry.and_then(|path| {
        if selected == 1 {
            let lang_id = crate::localize::LANGUAGE_LOADER.current_language();
            let language = lang_id.language.as_str();
            // Cache?
            cosmic::desktop::load_desktop_file(&[language.into()], path.into())
        } else {
            None
        }
    });

    let mut children: Vec<menu::Item<TabAction, String>> = Vec::new();
    match (&tab.mode, &tab.location) {
        (
            tab::Mode::App | tab::Mode::Desktop,
            Location::Desktop(..)
            | Location::Path(..)
            | Location::Search(SearchLocation::Path(..), ..)
            | Location::Search(SearchLocation::Recents, ..)
            | Location::Recents
            | Location::Network(_, _, Some(_)),
        ) => {
            if selected_trash_only {
                children.push(menu_item(fl!("open"), Action::Open));
                if !Trash::is_empty() {
                    children.push(menu_item(fl!("empty-trash"), Action::EmptyTrash));
                }
            } else if let Some(entry) = selected_desktop_entry {
                children.push(menu_item(fl!("open"), Action::Open));
                #[cfg(feature = "desktop")]
                {
                    children.extend(
                        entry
                            .desktop_actions
                            .into_iter()
                            .enumerate()
                            .map(|(i, action)| menu_item(action.name, Action::ExecEntryAction(i))),
                    );
                }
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
                if tab.location.is_recents() || matches!(tab.location, Location::Search(..)) {
                    children.push(menu_item(
                        fl!("open-item-location"),
                        Action::OpenItemLocation,
                    ));
                }
                // All selected items are directories
                if selected == selected_dir && matches!(tab.mode, tab::Mode::App) {
                    children.push(menu_item(fl!("open-in-new-tab"), Action::OpenInNewTab));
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
                let supported_archive_types = crate::archive::SUPPORTED_ARCHIVE_TYPES;
                selected_types.retain(|t| supported_archive_types.iter().copied().all(|m| *t != m));
                if selected_types.is_empty() {
                    children.push(menu_item(fl!("extract-here"), Action::ExtractHere));
                    children.push(menu_item(fl!("extract-to"), Action::ExtractTo));
                }
                children.push(menu_item(fl!("compress"), Action::Compress));
                children.push(menu::Item::Divider);

                //TODO: Print?
                children.push(menu_item(fl!("show-details"), Action::Preview));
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
                //TODO: need better designs for menu with no selection
                //TODO: have things like properties but they apply to the folder?
                if tab.location != Location::Recents {
                    children.push(menu_item(fl!("new-folder"), Action::NewFolder));
                    children.push(menu_item(fl!("new-file"), Action::NewFile));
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

                //TODO: only show if cosmic-settings is found?
                if matches!(tab.mode, tab::Mode::Desktop) {
                    children.push(menu::Item::Divider);
                    children.push(menu_item(
                        fl!("change-wallpaper"),
                        Action::CosmicSettingsWallpaper,
                    ));
                    children.push(menu_item(
                        fl!("desktop-appearance"),
                        Action::CosmicSettingsDesktop,
                    ));
                    children.push(menu_item(
                        fl!("display-settings"),
                        Action::CosmicSettingsDisplays,
                    ));
                }

                children.push(menu::Item::Divider);
                // TODO: Nested menu
                children.extend(sort_items(false));
                if matches!(tab.location, Location::Desktop(..)) {
                    children.push(menu::Item::Divider);
                    children.push(menu_item(
                        fl!("desktop-view-options"),
                        Action::DesktopViewOptions,
                    ));
                }
            }
        }
        (
            tab::Mode::Dialog(dialog_kind),
            Location::Desktop(..)
            | Location::Path(..)
            | Location::Search(SearchLocation::Path(..), ..)
            | Location::Search(SearchLocation::Recents, ..)
            | Location::Recents
            | Location::Network(_, _, Some(_)),
        ) => {
            if selected > 0 {
                if selected_dir == 1 && selected == 1 || selected_dir == 0 {
                    children.push(menu_item(fl!("open"), Action::Open));
                }
                if matches!(tab.location, Location::Search(..)) || tab.location.is_recents() {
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
                // TODO: Nested menu
                children.extend(sort_items(true));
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
    let sort_items = sort_menu_entries(Some(tab))
        .into_iter()
        .map(|(label, sort, dir)| {
            menu::Item::CheckBox(
                label,
                None,
                sort_name == sort && sort_direction == dir,
                Action::SetSort(sort, dir),
            )
        })
        .collect();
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
                widget::button::icon(widget::icon::from_name(if sort_direction {
                    "view-sort-ascending-symbolic"
                } else {
                    "view-sort-descending-symbolic"
                }))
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
                    menu::Item::CheckBox(
                        fl!("list-directories-first"),
                        None,
                        tab.config.folders_first,
                        Action::ToggleFoldersFirst,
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

pub fn menu_bar<'a>(
    core: &Core,
    tab_opt: Option<&Tab>,
    config: &Config,
    modifiers: &Modifiers,
    key_binds: &HashMap<KeyBind, Action>,
    clipboard_paste_available: bool,
) -> Element<'a, Message> {
    let sort_options = tab_opt.map(Tab::sort_options);
    let sort_items = sort_menu_entries(tab_opt)
        .into_iter()
        .map(|(label, sort, dir)| {
            menu::Item::CheckBox(
                label,
                None,
                sort_options.is_some_and(|(sort_name, sort_direction, _)| {
                    sort_name == sort && sort_direction == dir
                }),
                Action::SetSort(sort, dir),
            )
        })
        .collect();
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

    // Allow paste when clipboard has data and we're in a location that supports it
    let can_paste =
        clipboard_paste_available && tab_opt.is_some_and(|tab| tab.location.supports_paste());

    let (delete_item, delete_item_action) = if in_trash || modifiers.shift() {
        (fl!("delete-permanently"), Action::Delete)
    } else {
        (fl!("move-to-trash"), Action::Delete)
    };

    let mut view_items = vec![
        menu::Item::Button(fl!("zoom-in"), None, Action::ZoomIn),
        menu::Item::Button(fl!("default-size"), None, Action::ZoomDefault),
        menu::Item::Button(fl!("zoom-out"), None, Action::ZoomOut),
        menu::Item::Divider,
        menu::Item::CheckBox(
            fl!("grid-view"),
            None,
            tab_opt.is_some_and(|tab| matches!(tab.config.view, tab::View::Grid)),
            Action::TabViewGrid,
        ),
        menu::Item::CheckBox(
            fl!("list-view"),
            None,
            tab_opt.is_some_and(|tab| matches!(tab.config.view, tab::View::List)),
            Action::TabViewList,
        ),
    ];
    if let Some(tab) = tab_opt
        && matches!(tab.config.view, tab::View::List)
        && tab.columns_customizable()
    {
        view_items.push(menu::Item::Folder(
            fl!("columns"),
            column_items(&config.tab.columns, |action| action),
        ));
    }
    view_items.extend([
        menu::Item::Divider,
        menu::Item::CheckBox(
            fl!("show-hidden-files"),
            None,
            tab_opt.is_some_and(|tab| tab.config.show_hidden),
            Action::ToggleShowHidden,
        ),
        menu::Item::CheckBox(
            fl!("list-directories-first"),
            None,
            tab_opt.is_some_and(|tab| tab.config.folders_first),
            Action::ToggleFoldersFirst,
        ),
        menu::Item::CheckBox(
            fl!("calculate-folder-sizes"),
            None,
            tab_opt.is_some_and(|tab| tab.config.folder_sizes),
            Action::ToggleFolderSizes,
        ),
        menu::Item::CheckBox(
            fl!("show-details"),
            None,
            config.show_details,
            Action::Preview,
        ),
        menu::Item::Divider,
        menu_button_optional(
            fl!("gallery-preview"),
            Action::Gallery,
            selected_gallery > 0,
        ),
        menu::Item::Divider,
        menu::Item::Button(fl!("menu-settings"), None, Action::Settings),
        menu::Item::Divider,
        menu::Item::Button(fl!("menu-about"), None, Action::About),
    ]);

    responsive_menu_bar()
        .item_height(ItemHeight::Dynamic(40))
        .item_width(ItemWidth::Uniform(360))
        .spacing(theme::spacing().space_xxxs.into())
        .into_element(
            core,
            key_binds,
            MENU_ID.clone(),
            Message::Surface,
            vec![
                (
                    fl!("file"),
                    vec![
                        menu::Item::Button(fl!("new-tab"), None, Action::TabNew),
                        menu::Item::Button(fl!("new-window"), None, Action::WindowNew),
                        menu::Item::Button(fl!("new-folder"), None, Action::NewFolder),
                        menu::Item::Button(fl!("new-file"), None, Action::NewFile),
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
                        menu::Item::Divider,
                        menu_button_optional(fl!("rename"), Action::Rename, selected > 0),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("reload-folder"), None, Action::Reload),
                        menu::Item::Divider,
                        menu_button_optional(
                            fl!("add-to-sidebar"),
                            Action::AddToSidebar,
                            selected > 0,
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
                    ],
                ),
                (
                    (fl!("edit")),
                    vec![
                        menu_button_optional(fl!("cut"), Action::Cut, selected > 0),
                        menu_button_optional(fl!("copy"), Action::Copy, selected > 0),
                        menu_button_optional(fl!("move-to"), Action::MoveTo, selected > 0),
                        menu_button_optional(fl!("copy-to"), Action::CopyTo, selected > 0),
                        menu_button_optional(fl!("paste"), Action::Paste, can_paste),
                        menu::Item::Button(fl!("select-all"), None, Action::SelectAll),
                        menu::Item::Divider,
                        menu::Item::Button(fl!("history"), None, Action::EditHistory),
                    ],
                ),
                ((fl!("view")), view_items),
                ((fl!("sort")), sort_items),
            ],
        )
}

pub fn location_context_menu(ancestor_index: usize) -> Vec<menu::Tree<tab::Message>> {
    //TODO: only add some of these when in App mode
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
            .into_iter()
            .map(|(_, column, ascending)| (column, ascending))
            .collect()
    }

    #[test]
    fn sort_menu_follows_the_shown_columns() {
        use HeadingOptions::{Created, Modified, Name, Size, Type};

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

        config.columns.toggle(Modified);
        config.columns.toggle(Size);
        config.columns.toggle(Type);
        config.columns.toggle(Created);
        assert_eq!(sort_columns(config), [(Name, true), (Name, false)]);

        // Icon view has no columns, so hiding them there offers the same sorts as before
        config.view = tab::View::Grid;
        assert_eq!(sort_columns(config), defaults);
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
                menu_bar(&core, Some(&tab), &config, &modifiers, &key_binds, false),
            );
            let view = Point::new(130.0, 14.0);
            ui.point_at(view);
            let _ = ui.simulate([moved(view)]);
            let _ = ui.simulate(iced_test::simulator::click());
            let _ = ui.simulate([moved(view)]);

            let columns = Point::new(160.0, 227.0);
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
            let entry = Point::new(530.0, 227.0 + 36.0 * f32::from(row));
            ui.point_at(entry);
            let _ = ui.simulate([moved(Point::new(530.0, 227.0))]);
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
}
