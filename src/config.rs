// SPDX-License-Identifier: GPL-3.0-only

use std::any::TypeId;
use std::num::NonZeroU16;
use std::path::PathBuf;

use cosmic::cosmic_config::cosmic_config_derive::CosmicConfigEntry;
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::Subscription;
use cosmic::{Application, theme};
use serde::{Deserialize, Serialize};

use crate::FxOrderMap;
use crate::app::App;
use crate::columns::ColumnConfig;
use crate::grouping::GroupBy;
use crate::location::{Location, SearchLocation};
use crate::tab::{HeadingOptions, View};

pub use crate::context_action::{ContextActionPreset, ContextActionSelection};

pub const CONFIG_VERSION: u64 = 1;

pub const ICON_SIZE_LIST: u16 = 32;
pub const ICON_SIZE_LIST_CONDENSED: u16 = 48;
pub const ICON_SIZE_GRID: u16 = 64;
pub const ICON_SCALE_MAX: u16 = 5;

macro_rules! percent {
    ($perc:expr, $pixel:ident) => {
        (($perc.get() as f32 * $pixel as f32) / 100.).clamp(1., ($pixel * ICON_SCALE_MAX) as _)
    };
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AppTheme {
    Dark,
    Light,
    System,
}

impl AppTheme {
    pub fn theme(&self) -> theme::Theme {
        match self {
            Self::Dark => {
                let mut t = theme::system_dark();
                t.theme_type.prefer_dark(Some(true));
                t
            }
            Self::Light => {
                let mut t = theme::system_light();
                t.theme_type.prefer_dark(Some(false));
                t
            }
            Self::System => theme::system_preference(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Favorite {
    Home,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Path(PathBuf),
    Network {
        uri: String,
        name: String,
        path: PathBuf,
    },
    /// A path with a custom name chosen by the user
    Named {
        path: PathBuf,
        name: String,
    },
}

impl Favorite {
    pub fn from_path(path: PathBuf) -> Self {
        // Ensure that special folders are handled properly
        [
            Self::Home,
            Self::Documents,
            Self::Downloads,
            Self::Music,
            Self::Pictures,
            Self::Videos,
        ]
        .into_iter()
        .find(|fav| fav.path_opt().as_ref() == Some(&path))
        .unwrap_or(Self::Path(path))
    }

    pub fn path_opt(&self) -> Option<PathBuf> {
        match self {
            Self::Home => dirs::home_dir(),
            Self::Documents => dirs::document_dir(),
            Self::Downloads => dirs::download_dir(),
            Self::Music => dirs::audio_dir(),
            Self::Pictures => dirs::picture_dir(),
            Self::Videos => dirs::video_dir(),
            Self::Path(path) => Some(path.clone()),
            Self::Network { path, .. } => Some(path.clone()),
            Self::Named { path, .. } => Some(path.clone()),
        }
    }

    /// Name shown in the sidebar, or `None` if the path has no usable file name
    pub fn display_name(&self) -> Option<String> {
        match self {
            Self::Home => Some(crate::fl!("home")),
            Self::Named { name, .. } | Self::Network { name, .. } => Some(name.clone()),
            _ => self
                .path_opt()?
                .file_name()
                .and_then(|x| x.to_str())
                .map(ToString::to_string),
        }
    }

    /// Return this favorite with a custom sidebar label chosen by the user
    pub fn with_label(&self, name: &str) -> Self {
        match self {
            Self::Network { uri, path, .. } => Self::Network {
                uri: uri.clone(),
                name: name.to_string(),
                path: path.clone(),
            },
            other => match other.path_opt() {
                Some(path) => Self::Named {
                    path,
                    name: name.to_string(),
                },
                None => other.clone(),
            },
        }
    }
}

/// A search kept in the sidebar. Opening it searches again, so it lists the files that match
/// at that time; removing it forgets the search and touches no file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SavedSearch {
    pub name: String,
    /// Where it searches: a folder (with its subfolders), Recents or Trash
    pub scope: SearchLocation,
    /// The search text with its filters, such as `report type:pdf size>=1KB`
    pub query: String,
}

impl SavedSearch {
    /// A new run of this search, with hidden files as `show_hidden` says.
    pub fn location(&self, show_hidden: bool) -> Location {
        Location::Search(
            self.scope.clone(),
            self.query.clone(),
            show_hidden,
            std::time::Instant::now(),
        )
    }

    /// Whether `location` is a run of this search.
    pub fn matches(&self, location: &Location) -> bool {
        let Location::Search(scope, query, ..) = location else {
            return false;
        };
        if *query != self.query {
            return false;
        }
        match (&self.scope, scope) {
            (SearchLocation::Path(saved), SearchLocation::Path(path)) => {
                saved == path || Location::Path(saved.clone()).normalize().path_opt() == Some(path)
            }
            (saved, scope) => saved == scope,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TypeToSearch {
    Recursive,
    EnterPath,
    SelectByPrefix,
}

#[derive(Clone, CosmicConfigEntry, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct State {
    pub sort_names: FxOrderMap<String, (HeadingOptions, bool)>,
    pub dialog_sort_name: (HeadingOptions, bool),
    /// Folders whose list view grouping differs from [`TabConfig::group_by`]
    pub group_by: FxOrderMap<String, GroupBy>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            sort_names: FxOrderMap::from_iter(dirs::download_dir().into_iter().map(|dir| {
                (
                    Location::Path(dir).normalize().to_string(),
                    (HeadingOptions::Modified, false),
                )
            })),
            dialog_sort_name: (HeadingOptions::Modified, false),
            group_by: FxOrderMap::default(),
        }
    }
}

/// Folders that keep a choice of their own; the oldest choices are dropped first.
const MAX_GROUP_BY: usize = 999;

impl State {
    /// Remembers the grouping chosen for the folder `location`, or forgets the folder when
    /// the choice is `default`, and saves a change with `handler`.
    pub fn remember_group_by(
        &mut self,
        handler: Option<&cosmic_config::Config>,
        location: String,
        choice: GroupBy,
        default: GroupBy,
    ) {
        if self.update_group_by(location, choice, default)
            && let Some(handler) = handler
            && let Err(err) = cosmic_config::ConfigSet::set(handler, "group_by", &self.group_by)
        {
            log::warn!("Failed to save group by: {err:?}");
        }
    }

    /// Returns whether anything changed.
    fn update_group_by(&mut self, location: String, choice: GroupBy, default: GroupBy) -> bool {
        // Removed first so that a changed choice becomes the newest
        let old = self.group_by.remove(&location);
        if choice == default {
            return old.is_some();
        }
        self.group_by.insert(location, choice);
        if self.group_by.len() > MAX_GROUP_BY {
            self.group_by = self.group_by.split_off(self.group_by.len() - MAX_GROUP_BY);
        }
        old != Some(choice)
    }

    pub fn load() -> (Option<cosmic_config::Config>, Self) {
        match cosmic_config::Config::new_state(App::APP_ID, CONFIG_VERSION) {
            Ok(config_handler) => {
                let config = match Self::get_entry(&config_handler) {
                    Ok(ok) => ok,
                    Err((errs, config)) => {
                        log::info!("errors loading config: {errs:?}");
                        config
                    }
                };
                (Some(config_handler), config)
            }
            Err(err) => {
                log::error!("failed to create config handler: {err}");
                (None, Self::default())
            }
        }
    }

    pub fn subscription() -> Subscription<cosmic_config::Update<Self>> {
        struct ConfigSubscription;
        cosmic_config::config_state_subscription(
            TypeId::of::<ConfigSubscription>(),
            App::APP_ID.into(),
            CONFIG_VERSION,
        )
    }
}

/// Enough for the names of about a million local files, or a quarter of that on network
/// drives, where the details of files are remembered too.
pub const DEFAULT_SEARCH_MEMORY_MB: u16 = 64;

#[derive(Clone, CosmicConfigEntry, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Config {
    pub app_theme: AppTheme,
    pub dialog: DialogConfig,
    pub desktop: DesktopConfig,
    pub context_actions: Vec<ContextActionPreset>,
    pub thumb_cfg: ThumbCfg,
    pub favorites: Vec<Favorite>,
    /// Searches shown in the sidebar below the favorites
    pub saved_searches: Vec<SavedSearch>,
    pub show_details: bool,
    pub show_recents: bool,
    /// Megabytes that searches may use to remember the names in searched folders; 0 for none
    pub search_memory_mb: u16,
    /// Let searches for names go on in the contents of files
    pub search_contents: bool,
    pub tab: TabConfig,
    pub type_to_search: TypeToSearch,
    /// Let content searches ask the desktop's file indexer
    pub use_desktop_index: bool,
    /// Compare copied files with their sources, before a move removes them
    pub verify_copies: bool,
}

impl Config {
    pub fn new_network_favorite(&self, location: &Location) -> Option<Favorite> {
        let Location::Network(uri, name, Some(path)) = location else {
            return None;
        };
        if self
            .favorites
            .iter()
            .any(|favorite| favorite.path_opt().as_ref() == Some(path))
        {
            return None;
        }
        Some(Favorite::Network {
            uri: uri.clone(),
            name: name.clone(),
            path: path.clone(),
        })
    }

    pub fn load() -> (Option<cosmic_config::Config>, Self) {
        match cosmic_config::Config::new(App::APP_ID, CONFIG_VERSION) {
            Ok(config_handler) => {
                let config = match Self::get_entry(&config_handler) {
                    Ok(ok) => ok,
                    Err((errs, config)) => {
                        log::info!("errors loading config: {errs:?}");
                        config
                    }
                };
                (Some(config_handler), config)
            }
            Err(err) => {
                log::error!("failed to create config handler: {err}");
                (None, Self::default())
            }
        }
    }

    pub fn subscription() -> Subscription<cosmic_config::Update<Self>> {
        struct ConfigSubscription;
        cosmic_config::config_subscription(
            TypeId::of::<ConfigSubscription>(),
            App::APP_ID.into(),
            CONFIG_VERSION,
        )
    }

    /// Construct tab config for dialog
    pub const fn dialog_tab(&self) -> TabConfig {
        TabConfig {
            folders_first: self.dialog.folders_first,
            icon_sizes: self.dialog.icon_sizes,
            military_time: self.tab.military_time,
            show_hidden: self.dialog.show_hidden,
            single_click: false,
            view: self.dialog.view,
            columns: ColumnConfig::DEFAULT,
            group_by: GroupBy::None,
            exact_sizes: false,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app_theme: AppTheme::System,
            desktop: DesktopConfig::default(),
            dialog: DialogConfig::default(),
            context_actions: Vec::new(),
            thumb_cfg: ThumbCfg::default(),
            favorites: vec![
                Favorite::Home,
                Favorite::Documents,
                Favorite::Downloads,
                Favorite::Music,
                Favorite::Pictures,
                Favorite::Videos,
            ],
            saved_searches: Vec::new(),
            show_details: false,
            show_recents: true,
            search_memory_mb: DEFAULT_SEARCH_MEMORY_MB,
            search_contents: true,
            tab: TabConfig::default(),
            type_to_search: TypeToSearch::Recursive,
            use_desktop_index: false,
            verify_copies: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, CosmicConfigEntry, Deserialize, Serialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub grid_spacing: NonZeroU16,
    pub icon_size: NonZeroU16,
    pub show_content: bool,
    pub show_mounted_drives: bool,
    pub show_trash: bool,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            grid_spacing: 100.try_into().unwrap(),
            icon_size: 100.try_into().unwrap(),
            show_content: true,
            show_mounted_drives: false,
            show_trash: false,
        }
    }
}

impl DesktopConfig {
    pub fn grid_spacing_for(&self, space: u16) -> u16 {
        percent!(self.grid_spacing, space) as _
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, CosmicConfigEntry, Deserialize, Serialize)]
#[serde(default)]
pub struct DialogConfig {
    /// Show folders before files
    pub folders_first: bool,
    /// Icon zoom
    pub icon_sizes: IconSizes,
    /// Show details sidebar
    pub show_details: bool,
    /// Show hidden files and folders
    pub show_hidden: bool,
    /// Selected view, grid or list
    pub view: View,
}

impl Default for DialogConfig {
    fn default() -> Self {
        Self {
            folders_first: false,
            icon_sizes: IconSizes::default(),
            show_details: true,
            show_hidden: false,
            view: View::List,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, CosmicConfigEntry, Deserialize, Serialize)]
#[serde(default)]
pub struct ThumbCfg {
    pub jobs: NonZeroU16,
    pub max_mem_mb: NonZeroU16,
    pub max_size_mb: NonZeroU16,
}

impl Default for ThumbCfg {
    fn default() -> Self {
        Self {
            jobs: 4.try_into().unwrap(),
            max_mem_mb: 2000.try_into().unwrap(),
            max_size_mb: 64.try_into().unwrap(),
        }
    }
}

/// Global and local [`crate::tab::Tab`] config.
///
/// [`TabConfig`] contains options that are passed to each instance of [`crate::tab::Tab`].
/// These options are set globally through the main config, but each tab may change options
/// locally. Local changes aren't saved to the main config.
#[derive(Clone, Copy, Debug, Eq, PartialEq, CosmicConfigEntry, Deserialize, Serialize)]
#[serde(default)]
pub struct TabConfig {
    /// Show folders before files
    pub folders_first: bool,
    /// Icon zoom
    pub icon_sizes: IconSizes,
    #[serde(skip)]
    /// 24 hour clock; this is neither serialized nor deserialized because we use the user's global
    /// preference rather than save it
    pub military_time: bool,
    /// Show hidden files and folders
    pub show_hidden: bool,
    /// Single click to open
    pub single_click: bool,
    /// Selected view, grid or list
    pub view: View,
    /// List view columns
    pub columns: ColumnConfig,
    /// List view grouping of folders without a choice of their own, see [`State::group_by`]
    pub group_by: GroupBy,
    /// Show every byte of the sizes in the list view
    pub exact_sizes: bool,
}

impl Default for TabConfig {
    fn default() -> Self {
        Self {
            folders_first: true,
            icon_sizes: IconSizes::default(),
            military_time: false,
            show_hidden: false,
            single_click: false,
            view: View::List,
            columns: ColumnConfig::DEFAULT,
            group_by: GroupBy::None,
            exact_sizes: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, CosmicConfigEntry, Deserialize, Serialize)]
#[serde(default)]
pub struct IconSizes {
    pub list: NonZeroU16,
    pub grid: NonZeroU16,
}

impl Default for IconSizes {
    fn default() -> Self {
        Self {
            list: 100.try_into().unwrap(),
            grid: 100.try_into().unwrap(),
        }
    }
}

impl IconSizes {
    pub fn list(&self) -> u16 {
        percent!(self.list, ICON_SIZE_LIST) as _
    }

    pub fn list_condensed(&self) -> u16 {
        percent!(self.list, ICON_SIZE_LIST_CONDENSED) as _
    }

    pub fn grid(&self) -> u16 {
        percent!(self.grid, ICON_SIZE_GRID) as _
    }
}

pub const TIME_CONFIG_ID: &str = "com.system76.CosmicAppletTime";

#[derive(Debug, Default, Clone, CosmicConfigEntry, PartialEq, Eq)]
#[version = 1]
pub struct TimeConfig {
    pub military_time: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_choice_to_calculate_folder_sizes_is_ignored() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let config = cosmic_config::Config::with_custom_path(
            "folder-sizes-test",
            CONFIG_VERSION,
            dir.path().to_path_buf(),
        )
        .expect("config directory");
        let stored = StoredTabConfig {
            show_hidden: true,
            folder_sizes: true,
        };
        cosmic_config::ConfigSet::set(&config, "tab", stored).expect("write");

        let loaded = Config::get_entry(&config).unwrap_or_else(|(_, config)| config);
        let expected = TabConfig {
            show_hidden: true,
            ..TabConfig::default()
        };
        assert_eq!(loaded.tab, expected);
        Ok(())
    }

    #[derive(Serialize)]
    #[serde(rename = "TabConfig")]
    struct StoredTabConfig {
        show_hidden: bool,
        folder_sizes: bool,
    }

    #[test]
    fn exact_sizes_are_off_for_old_settings_and_are_saved() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || {
            cosmic_config::Config::with_custom_path(
                "exact-sizes-test",
                CONFIG_VERSION,
                dir.path().to_path_buf(),
            )
            .expect("config directory")
        };
        let load = || Config::get_entry(&open()).unwrap_or_else(|(_, config)| config);

        cosmic_config::ConfigSet::set(&open(), "tab", OldTabConfig { show_hidden: true })
            .expect("write");
        assert!(!load().tab.exact_sizes);

        let mut tab = load().tab;
        tab.exact_sizes = true;
        cosmic_config::ConfigSet::set(&open(), "tab", tab).expect("write");
        assert_eq!(load().tab, tab);
        // Dialogs keep the short sizes
        assert!(!load().dialog_tab().exact_sizes);
        Ok(())
    }

    #[derive(Serialize)]
    #[serde(rename = "TabConfig")]
    struct OldTabConfig {
        show_hidden: bool,
    }

    #[test]
    fn grouping_defaults_to_none_for_old_settings_and_persists_per_folder() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || {
            cosmic_config::Config::with_custom_path(
                "group-by-test",
                CONFIG_VERSION,
                dir.path().to_path_buf(),
            )
            .expect("config directory")
        };
        let config = || Config::get_entry(&open()).unwrap_or_else(|(_, config)| config);
        let state = || State::get_entry(&open()).unwrap_or_else(|(_, state)| state);

        // Settings and state as written before there was grouping
        cosmic_config::ConfigSet::set(&open(), "tab", OldTabConfig { show_hidden: true })
            .expect("write");
        let sorts = FxOrderMap::from_iter([("/a".to_string(), (HeadingOptions::Size, true))]);
        cosmic_config::ConfigSet::set(&open(), "sort_names", sorts.clone()).expect("write");
        assert!(config().tab.show_hidden);
        assert_eq!(config().tab.group_by, GroupBy::None);
        assert_eq!(config().dialog_tab().group_by, GroupBy::None);
        assert_eq!(state().sort_names, sorts);
        assert!(state().group_by.is_empty());

        // The choices are saved as they are made
        let choose = |location: &str, choice, default| {
            state().remember_group_by(Some(&open()), location.into(), choice, default);
        };
        choose("/a", GroupBy::Kind, GroupBy::None);
        choose("/b", GroupBy::Size, GroupBy::None);

        // A restart reads the choices back, beside the sorts
        let stored = state();
        assert_eq!(stored.group_by.get("/a"), Some(&GroupBy::Kind));
        assert_eq!(stored.group_by.get("/b"), Some(&GroupBy::Size));
        assert_eq!(stored.sort_names, sorts);

        // Choosing the default forgets the folder, which then follows the default again
        choose("/a", GroupBy::None, GroupBy::None);
        choose("/never", GroupBy::None, GroupBy::None);
        // With another default, None is a choice worth keeping
        choose("/c", GroupBy::None, GroupBy::Modified);
        assert_eq!(
            state().group_by.iter().collect::<Vec<_>>(),
            [
                (&"/b".to_string(), &GroupBy::Size),
                (&"/c".to_string(), &GroupBy::None)
            ]
        );

        let mut settings = config();
        let mut tab = settings.tab;
        tab.group_by = GroupBy::Modified;
        settings.set_tab(&open(), tab).expect("write");
        assert_eq!(config().tab.group_by, GroupBy::Modified);
        Ok(())
    }

    #[test]
    fn remembered_groupings_are_limited_to_the_newest() {
        let mut state = State::default();
        for i in 0..=MAX_GROUP_BY {
            state.remember_group_by(None, format!("/{i}"), GroupBy::Kind, GroupBy::None);
        }
        assert_eq!(state.group_by.len(), MAX_GROUP_BY);
        assert!(!state.group_by.contains_key("/0"));
        assert!(state.group_by.contains_key(&format!("/{MAX_GROUP_BY}")));
    }

    #[test]
    fn new_network_favorite_preserves_location() {
        let config = Config::default();
        let location = Location::Network(
            "smb://server/shared%20files/".to_string(),
            "Shared files on server".to_string(),
            Some(PathBuf::from("/run/mount/shared files")),
        );
        assert_eq!(
            config.new_network_favorite(&location),
            Some(Favorite::Network {
                uri: "smb://server/shared%20files/".to_string(),
                name: "Shared files on server".to_string(),
                path: PathBuf::from("/run/mount/shared files"),
            })
        );
    }

    #[test]
    fn new_network_favorite_rejects_any_favorite_with_same_path() {
        let location = Location::Network(
            "smb://server/share/".to_string(),
            "share on server".to_string(),
            Some(PathBuf::from("/run/mount/share")),
        );
        let mut config = Config::default();
        for existing in [
            Favorite::Network {
                uri: "smb://server/share/".to_string(),
                name: "Backup".to_string(),
                path: PathBuf::from("/run/mount/share"),
            },
            Favorite::Path(PathBuf::from("/run/mount/share")),
            Favorite::Named {
                path: PathBuf::from("/run/mount/share"),
                name: "Backup".to_string(),
            },
        ] {
            config.favorites = vec![existing];
            assert_eq!(
                config.new_network_favorite(&location),
                None,
                "{:?}",
                config.favorites
            );
        }
    }

    #[test]
    fn new_network_favorite_allows_share_with_bookmarked_subfolder() {
        let location = Location::Network(
            "smb://server/share/".to_string(),
            "share on server".to_string(),
            Some(PathBuf::from("/run/mount/share")),
        );
        let mut config = Config::default();
        config.favorites.push(Favorite::Network {
            uri: "smb://server/share/subfolder/".to_string(),
            name: "subfolder".to_string(),
            path: PathBuf::from("/run/mount/share/subfolder"),
        });
        assert_eq!(
            config.new_network_favorite(&location),
            Some(Favorite::Network {
                uri: "smb://server/share/".to_string(),
                name: "share on server".to_string(),
                path: PathBuf::from("/run/mount/share"),
            })
        );
    }

    #[test]
    fn new_network_favorite_rejects_local_and_unmounted_locations() {
        let config = Config::default();
        for location in [
            Location::Path(PathBuf::from("/tmp")),
            Location::Recents,
            Location::Trash,
            Location::Network("network:///".to_string(), "Networks".to_string(), None),
            Location::Network("smb://server/share/".to_string(), "share".to_string(), None),
        ] {
            assert_eq!(config.new_network_favorite(&location), None, "{location:?}");
        }
    }

    #[test]
    fn favorite_with_label_converts_path_to_named() {
        let favorite = Favorite::Path(PathBuf::from("/some/dir"));
        assert_eq!(
            favorite.with_label("Custom"),
            Favorite::Named {
                path: PathBuf::from("/some/dir"),
                name: "Custom".to_string(),
            }
        );
    }

    #[test]
    fn favorite_with_label_updates_network_in_place() {
        let favorite = Favorite::Network {
            uri: "sftp://example.com/".to_string(),
            name: "example.com".to_string(),
            path: PathBuf::from("/run/mount/example"),
        };
        assert_eq!(
            favorite.with_label("Custom"),
            Favorite::Network {
                uri: "sftp://example.com/".to_string(),
                name: "Custom".to_string(),
                path: PathBuf::from("/run/mount/example"),
            }
        );
    }

    #[test]
    fn favorite_with_label_converts_special_folder_to_named() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            Favorite::Home.with_label("Custom"),
            Favorite::Named {
                path: home,
                name: "Custom".to_string(),
            }
        );
    }

    #[test]
    fn config_without_columns_loads_defaults_and_column_choices_persist() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            cosmic_config::Config::with_custom_path(
                App::APP_ID,
                CONFIG_VERSION,
                dir.path().to_owned(),
            )
            .unwrap()
        };
        let load = || Config::get_entry(&open()).unwrap_or_else(|(_, config)| config);

        // The "tab" entry as written before columns could be configured
        let entry_dir = dir
            .path()
            .join("cosmic")
            .join(App::APP_ID)
            .join(format!("v{CONFIG_VERSION}"));
        std::fs::create_dir_all(&entry_dir).unwrap();
        std::fs::write(
            entry_dir.join("tab"),
            "(folders_first: false, icon_sizes: (list: 125, grid: 100), \
             show_hidden: true, single_click: false, view: List)",
        )
        .unwrap();

        let mut config = load();
        assert!(config.tab.show_hidden && !config.tab.folders_first);
        assert_eq!(config.tab.columns, ColumnConfig::default());
        let columns = config.tab.columns;
        assert!(columns.show_modified && columns.show_size);
        assert!(!columns.show_created && !columns.show_type);
        assert!(!columns.show_owner && !columns.show_permissions && !columns.show_extension);

        let mut tab = config.tab;
        tab.columns.toggle(HeadingOptions::Type);
        tab.columns.toggle(HeadingOptions::Size);
        tab.columns.toggle(HeadingOptions::Owner);
        tab.columns.toggle(HeadingOptions::Permissions);
        tab.columns.toggle(HeadingOptions::Extension);
        tab.columns.modified_width = 260;
        config.set_tab(&open(), tab).unwrap();

        // A restart reads them back
        assert_eq!(load().tab, tab);
        let columns = load().tab.columns;
        assert!(columns.show_owner && columns.show_permissions && columns.show_extension);
    }

    #[test]
    fn favorite_display_name() {
        assert_eq!(
            Favorite::Path(PathBuf::from("/some/dir")).display_name(),
            Some("dir".to_string())
        );
        assert_eq!(Favorite::Path(PathBuf::from("/")).display_name(), None);
        assert_eq!(
            Favorite::Named {
                path: PathBuf::from("/some/dir"),
                name: "Custom".to_string(),
            }
            .display_name(),
            Some("Custom".to_string())
        );
    }
}
