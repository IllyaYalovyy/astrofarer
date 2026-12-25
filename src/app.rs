// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use crate::scan::has_recents;
use crate::trash::TrashItem;
use cosmic::app::{self, Core, Task, context_drawer};
use cosmic::core::Auto;
use cosmic::cosmic_config::{self, ConfigSet};
use cosmic::iced::clipboard::dnd::DndAction;
use cosmic::iced::core::SmolStr;
use cosmic::iced::core::widget::operation::focusable::unfocus;
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::key::Physical;
use cosmic::iced::keyboard::{Event as KeyEvent, Key, Modifiers};
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use cosmic::iced::platform_specific::shell::wayland::commands::overlap_notify::overlap_notify;
use cosmic::iced::runtime::{clipboard, task};
use cosmic::iced::widget::button::focus;
use cosmic::iced::widget::scrollable;
use cosmic::iced::widget::scrollable::AbsoluteOffset;
use cosmic::iced::window::{self, Event as WindowEvent, Id as WindowId};
use cosmic::iced::{self, Alignment, Event, Length, Size, Subscription, event, mouse, stream};
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use cosmic::iced::{
    Limits, Point, Rectangle,
    event::wayland::{Event as WaylandEvent, OutputEvent, OverlapNotifyEvent},
    platform_specific::runtime::wayland::layer_surface::{
        IcedMargin, IcedOutput, SctkLayerSurfaceSettings,
    },
    platform_specific::shell::wayland::commands::layer_surface::{
        Anchor, KeyboardInteractivity, Layer, destroy_layer_surface,
    },
};
use cosmic::widget::about::About;
use cosmic::widget::dnd_destination::DragId;
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::segmented_button::{self, Entity, ReorderEvent};
use cosmic::widget::{self, icon, settings, space};
use cosmic::{Application, ApplicationExt, Element, cosmic_theme, executor, surface, theme};
use mime_guess::Mime;
use notify_debouncer_full::notify::{self, RecommendedWatcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache, new_debouncer};
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::Key as SlotMapKey;
use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{self, Duration, Instant};
use std::{env, fmt, fs, io, process};
use tokio::sync::{mpsc, watch};
#[cfg(all(feature = "wayland", feature = "desktop-applet"))]
use wayland_client::{Proxy, protocol::wl_output::WlOutput};

pub use crate::archive::{ArchiveType, CompressionLevel, CompressionThreads};
use crate::clipboard::{
    ClipboardCache, ClipboardCopy, ClipboardKind, ClipboardPaste, ClipboardPasteImage,
    ClipboardPasteText, ClipboardPasteVideo,
};
use crate::compare::{self, Difference};
use crate::config::{
    AppTheme, Config, DesktopConfig, Favorite, IconSizes, SavedSearch, State, TIME_CONFIG_ID,
    TabConfig, TimeConfig, TypeToSearch,
};
use crate::dialog::{Dialog, DialogKind, DialogMessage, DialogResult, DialogSettings};
use crate::folder_size;
use crate::git_status::{GitBadges, read_badges};
use crate::grouping::GroupBy;
use crate::item::{FsKind, Item, ItemMetadata, folder_icon_symbolic, item_from_path};
use crate::key_bind::key_binds;
use crate::localize::LANGUAGE_SORTER;
use crate::location::{Location, SearchLocation};
use crate::mime_app::{self, MimeApp, MimeAppCache, MimeAppMatch};
use crate::mounter::{
    MOUNTERS, MounterAuth, MounterItem, MounterItems, MounterKey, MounterMessage,
};
use crate::name_check::NameCheck;
use crate::operation::progress_text::{
    ProgressTracker, Rates, combined_rate_text, combined_status,
};
use crate::operation::progress_view::{footer_body, pending_row, search_row};
use crate::operation::{
    Controller, ControllerStatus, Operation, OperationError, OperationErrorType,
    OperationSelection, Password, ReplaceResult, copy_unique_path, overlapping_move,
};
use crate::path_bar::Places;
use crate::sidebar::{self, FavoriteMove, FavoriteRow, FavoriteRows};
use crate::spawn_detached::spawn_detached;
use crate::split::{PaneFocus, Split};
use crate::tab::{self, HOVER_DURATION, HeadingOptions, SORT_OPTION_FALLBACK, Tab};
use crate::tabs::Tabs;
use crate::templates::Templates;
use crate::trash::{Trash, TrashExt};
use crate::zoom::{zoom_in_view, zoom_out_view, zoom_to_default};
use crate::{FxOrderMap, context_action, fl, home_dir, menu, mime_icon};

static PERMANENT_DELETE_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("permanent-delete-button"));

static DELETE_TRASH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("delete-trash-button"));

static OPEN_WITH_ALWAYS_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("open-with-always-button"));
static CONFIRM_OPEN_WITH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("confirm-open-with-button"));

static CONFIRM_CONTEXT_ACTION_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("confirm-context-action-button"));

static EMPTY_TRASH_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("empty-trash-button"));

static SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("set-executable-and-launch-confirm-button"));

static FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("favorite-path-error-remove-button"));

static MOUNT_ERROR_TRY_AGAIN_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("mount-error-try-again-button"));

pub(crate) static REPLACE_BUTTON_ID: LazyLock<widget::Id> =
    LazyLock::new(|| widget::Id::new("replace-button"));

#[derive(Clone, Debug)]
pub enum Mode {
    App,
    Desktop,
}

#[derive(Clone, Debug)]
pub struct Flags {
    pub config_handler: Option<cosmic_config::Config>,
    pub config: Config,
    pub state_handler: Option<cosmic_config::Config>,
    pub state: State,
    pub mode: Mode,
    pub locations: Vec<Location>,
    pub uris: Vec<url::Url>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    About,
    AddToSidebar,
    CalculateAllFolderSizes,
    CalculateSelectedFolderSizes,
    StopFolderSizes,
    Compress,
    Copy,
    CopyPath,
    CopyTo,
    Cut,
    CosmicSettingsDesktop,
    CosmicSettingsDisplays,
    CosmicSettingsWallpaper,
    DesktopViewOptions,
    Delete,
    EditHistory,
    EditLocation,
    Eject,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(usize),
    ExtractHere,
    ExtractTo,
    Gallery,
    HistoryNext,
    HistoryPrevious,
    ItemDown,
    ItemLeft,
    ItemPageDown,
    ItemPageUp,
    ItemRight,
    ItemUp,
    LocationUp,
    MoveTo,
    NewFile,
    NewFolder,
    /// The template of this generation and index in [`Templates`]
    NewFromTemplate(u32, usize),
    Open,
    OpenInNewTab,
    OpenInNewWindow,
    OpenItemLocation,
    OpenTerminal,
    OpenWith,
    RunContextAction(usize),
    Paste,
    PermanentlyDelete,
    Preview,
    Reload,
    RemoveFromRecents,
    Rename,
    RestoreFromTrash,
    SearchActivate,
    SelectFirst,
    SelectLast,
    SelectAll,
    SetGroupBy(GroupBy),
    SetSort(HeadingOptions, bool),
    Settings,
    SplitCompare,
    SplitCompareContents,
    SplitFocusOther,
    SplitOpenOpposite,
    SplitSelectChanged,
    SplitSwap,
    SplitSyncPreview,
    SplitView,
    TabClose,
    TabNew,
    TabNext,
    TabPrev,
    TabViewGrid,
    TabViewList,
    ToggleColumn(HeadingOptions),
    ToggleExactSizes,
    ToggleFoldersFirst,
    ToggleShowHidden,
    ToggleSort(HeadingOptions),
    VerifyArchive,
    WindowClose,
    WindowNew,
    ZoomDefault,
    ZoomIn,
    ZoomOut,
    Recents,
    SaveSearch,
}

impl Action {
    const fn message(&self, entity_opt: Option<Entity>) -> Message {
        match self {
            Self::About => Message::ToggleContextPage(ContextPage::About),
            Self::AddToSidebar => Message::AddToSidebar(entity_opt),
            Self::SaveSearch => Message::SaveSearch(entity_opt),
            Self::CalculateAllFolderSizes => {
                Message::TabMessage(entity_opt, tab::Message::CalculateAllFolderSizes)
            }
            Self::CalculateSelectedFolderSizes => {
                Message::TabMessage(entity_opt, tab::Message::CalculateSelectedFolderSizes)
            }
            Self::StopFolderSizes => Message::TabMessage(entity_opt, tab::Message::StopFolderSizes),
            Self::Compress => Message::Compress(entity_opt),
            Self::Copy => Message::Copy(entity_opt),
            Self::CopyPath => Message::CopyPath(entity_opt),
            Self::CopyTo => Message::CopyTo(entity_opt),
            Self::Cut => Message::Cut(entity_opt),
            Self::CosmicSettingsDesktop => Message::CosmicSettings("desktop"),
            Self::CosmicSettingsDisplays => Message::CosmicSettings("displays"),
            Self::CosmicSettingsWallpaper => Message::CosmicSettings("wallpaper"),
            Self::Delete => Message::Delete(entity_opt),
            Self::DesktopViewOptions => Message::DesktopViewOptions,
            Self::EditHistory => Message::ToggleContextPage(ContextPage::EditHistory),
            Self::EditLocation => Message::TabMessage(entity_opt, tab::Message::EditLocationEnable),
            Self::Eject => Message::Eject,
            Self::EmptyTrash => Message::TabMessage(None, tab::Message::EmptyTrash),
            Self::ExtractHere => Message::ExtractHere(entity_opt),
            Self::ExtractTo => Message::ExtractTo(entity_opt),
            Self::VerifyArchive => Message::VerifyArchive(entity_opt),
            #[cfg(feature = "desktop")]
            Self::ExecEntryAction(action) => {
                Message::TabMessage(entity_opt, tab::Message::ExecEntryAction(None, *action))
            }
            Self::Gallery => Message::TabMessage(entity_opt, tab::Message::GalleryToggle),
            Self::HistoryNext => Message::TabMessage(entity_opt, tab::Message::GoNext),
            Self::HistoryPrevious => Message::TabMessage(entity_opt, tab::Message::GoPrevious),
            Self::ItemDown => Message::TabMessage(entity_opt, tab::Message::ItemDown),
            Self::ItemLeft => Message::TabMessage(entity_opt, tab::Message::ItemLeft),
            Self::ItemPageDown => Message::TabMessage(entity_opt, tab::Message::ItemPageDown),
            Self::ItemPageUp => Message::TabMessage(entity_opt, tab::Message::ItemPageUp),
            Self::ItemRight => Message::TabMessage(entity_opt, tab::Message::ItemRight),
            Self::ItemUp => Message::TabMessage(entity_opt, tab::Message::ItemUp),
            Self::LocationUp => Message::TabMessage(entity_opt, tab::Message::LocationUp),
            Self::MoveTo => Message::MoveTo(entity_opt),
            Self::NewFile => Message::NewItem(entity_opt, false),
            Self::NewFolder => Message::NewItem(entity_opt, true),
            Self::NewFromTemplate(generation, index) => {
                Message::NewFromTemplate(entity_opt, *generation, *index)
            }
            Self::Open => Message::TabMessage(entity_opt, tab::Message::Open(None)),
            Self::OpenInNewTab => Message::OpenInNewTab(entity_opt),
            Self::OpenInNewWindow => Message::OpenInNewWindow(entity_opt),
            Self::OpenItemLocation => Message::OpenItemLocation(entity_opt),
            Self::OpenTerminal => Message::OpenTerminal(entity_opt),
            Self::OpenWith => Message::OpenWithDialog(entity_opt),
            Self::RunContextAction(action) => {
                Message::TabMessage(entity_opt, tab::Message::RunContextAction(*action))
            }
            Self::Paste => Message::Paste(entity_opt),
            Self::PermanentlyDelete => Message::PermanentlyDelete(entity_opt),
            Self::Preview => Message::Preview(entity_opt),
            Self::Reload => Message::TabMessage(entity_opt, tab::Message::Reload),
            Self::RemoveFromRecents => Message::RemoveFromRecents(entity_opt),
            Self::Rename => Message::Rename(entity_opt),
            Self::RestoreFromTrash => Message::RestoreFromTrash(entity_opt),
            Self::SearchActivate => Message::SearchActivate,
            Self::SelectAll => Message::TabMessage(entity_opt, tab::Message::SelectAll),
            Self::SelectFirst => Message::TabMessage(entity_opt, tab::Message::SelectFirst),
            Self::SelectLast => Message::TabMessage(entity_opt, tab::Message::SelectLast),
            Self::SetGroupBy(group_by) => {
                Message::TabMessage(entity_opt, tab::Message::SetGroupBy(*group_by))
            }
            Self::SetSort(sort, dir) => {
                Message::TabMessage(entity_opt, tab::Message::SetSort(*sort, *dir))
            }
            Self::Settings => Message::ToggleContextPage(ContextPage::Settings),
            Self::SplitCompare => Message::SplitCompare,
            Self::SplitCompareContents => Message::SplitCompareContents,
            Self::SplitSelectChanged => Message::SplitSelectChanged,
            Self::SplitFocusOther => Message::SplitFocusOther,
            Self::SplitOpenOpposite => Message::SplitOpenOpposite(entity_opt),
            Self::SplitSwap => Message::SplitSwap,
            Self::SplitSyncPreview => Message::SplitSyncPreview,
            Self::SplitView => Message::SplitToggle,
            Self::TabClose => Message::TabClose(entity_opt),
            Self::TabNew => Message::TabNew,
            Self::TabNext => Message::TabNext,
            Self::TabPrev => Message::TabPrev,
            Self::TabViewGrid => Message::TabView(entity_opt, tab::View::Grid),
            Self::TabViewList => Message::TabView(entity_opt, tab::View::List),
            Self::ToggleColumn(column) => Message::ToggleColumn(*column),
            Self::ToggleExactSizes => Message::ToggleExactSizes,
            Self::ToggleFoldersFirst => Message::ToggleFoldersFirst,
            Self::ToggleShowHidden => Message::ToggleShowHidden,
            Self::ToggleSort(sort) => {
                Message::TabMessage(entity_opt, tab::Message::ToggleSort(*sort))
            }
            Self::WindowClose => Message::WindowClose,
            Self::WindowNew => Message::WindowNew,
            Self::ZoomDefault => Message::ZoomDefault(entity_opt),
            Self::ZoomIn => Message::ZoomIn(entity_opt),
            Self::ZoomOut => Message::ZoomOut(entity_opt),
            Self::Recents => Message::Recents,
        }
    }
}

impl MenuAction for Action {
    type Message = Message;

    fn message(&self) -> Message {
        self.message(None)
    }
}

#[derive(Clone, Debug)]
pub struct PreviewItem(pub Box<Item>);

impl PartialEq for PreviewItem {
    fn eq(&self, other: &Self) -> bool {
        self.0.location_opt == other.0.location_opt
    }
}

impl Eq for PreviewItem {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewKind {
    Custom(PreviewItem),
    Location(Location),
    Selected,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NavMenuAction {
    AddToSidebar(segmented_button::Entity),
    ClearRecents,
    EmptyTrash,
    Open(segmented_button::Entity),
    OpenWith(segmented_button::Entity),
    OpenInNewTab(segmented_button::Entity),
    OpenInNewWindow(segmented_button::Entity),
    OpenInSplitView(segmented_button::Entity),
    MoveUp(segmented_button::Entity),
    MoveDown(segmented_button::Entity),
    Preview(segmented_button::Entity),
    RunContextAction(segmented_button::Entity, usize),
    RemoveFromSidebar(segmented_button::Entity),
    ChangeSidebarLabel(segmented_button::Entity),
}

impl MenuAction for NavMenuAction {
    type Message = cosmic::Action<Message>;

    fn message(&self) -> Self::Message {
        cosmic::Action::App(Message::NavMenuAction(*self))
    }
}

/// Messages that are used specifically by our [`App`].
#[derive(Clone, Debug)]
pub enum Message {
    AddToSidebar(Option<Entity>),
    AppTheme(AppTheme),
    AvailableSpace(Entity, PathBuf, Option<u64>),
    CloseToast(widget::ToastId),
    Compress(Option<Entity>),
    Config(Config),
    Copy(Option<Entity>),
    CopyPath(Option<Entity>),
    CopyTo(Option<Entity>),
    CopyToResult(DialogResult),
    CosmicSettings(&'static str),
    Cut(Option<Entity>),
    Delete(Option<Entity>),
    DesktopConfig(DesktopConfig),
    DesktopViewOptions,
    DesktopDialogs(bool),
    DialogCancel,
    DialogComplete,
    Eject,
    FileDialogMessage(DialogMessage),
    DialogPush(DialogPage, Option<widget::Id>),
    DialogUpdate(DialogPage),
    DialogUpdateComplete(DialogPage),
    ExtractHere(Option<Entity>),
    ExtractTo(Option<Entity>),
    ExtractToResult(DialogResult),
    VerifyArchive(Option<Entity>),
    Focused(window::Id),
    /// The badges read for the files of these folders
    GitBadges(Vec<PathBuf>, Arc<GitBadges>),
    Key(window::Id, Modifiers, Key, Physical, Option<SmolStr>),
    LaunchUrl(String),
    MaybeExit,
    ModifiersChanged(window::Id, Modifiers),
    MounterItems(MounterKey, MounterItems),
    MountResult(MounterKey, MounterItem, Result<bool, String>),
    Mouse(window::Id, mouse::Button),
    MoveTo(Option<Entity>),
    MoveToResult(DialogResult),
    NavBarClose(Entity),
    NavBarContext(Entity),
    NavFavoriteMove(Entity, FavoriteMove),
    /// Folders were dropped between favorites, before this favorite row.
    NavFolderDrop(usize, Vec<PathBuf>),
    NavMenuAction(NavMenuAction),
    /// Keep the search of a tab in the sidebar
    SaveSearch(Option<Entity>),
    NetworkAuth(MounterKey, String, MounterAuth, mpsc::Sender<MounterAuth>),
    NetworkDriveInput(String),
    NetworkDriveOpenEntityAfterMount {
        entity: Entity,
    },
    NetworkDriveOpenTabAfterMount {
        location: Location,
    },
    NetworkDriveSubmit,
    NetworkResult(MounterKey, String, Result<bool, String>),
    NewItem(Option<Entity>, bool),
    NewFromTemplate(Option<Entity>, u32, usize),
    #[cfg(feature = "notify")]
    Notification(Arc<std::sync::Mutex<notify_rust::NotificationHandle>>),
    NotifyEvents(Vec<DebouncedEvent>),
    NotifyWatcher(WatcherWrapper),
    OpenTerminal(Option<Entity>),
    OpenInNewTab(Option<Entity>),
    OpenInNewWindow(Option<Entity>),
    OpenItemLocation(Option<Entity>),
    OpenWithAlways(bool),
    OpenWithBrowse,
    OpenWithDialog(Option<Entity>),
    OpenWithSelection(usize),
    OpenWithSearchClear,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    Overlap(window::Id, OverlapNotifyEvent),
    Paste(Option<Entity>),
    PasteContents(PathBuf, ClipboardPaste),
    PasteImage(PathBuf),
    PasteImageContents(PathBuf, ClipboardPasteImage),
    PasteText(PathBuf),
    PasteTextContents(PathBuf, ClipboardPasteText),
    PasteVideo(PathBuf),
    PasteVideoContents(PathBuf, ClipboardPasteVideo),
    CheckClipboard,
    CheckClipboardImage,
    CheckClipboardVideo,
    CheckClipboardText,
    RetryCheckClipboard(ClipboardCache),
    ClipboardCached(ClipboardCache),
    PendingCancel(u64),
    PendingCancelAll,
    PendingComplete(u64, OperationSelection),
    PendingDismiss,
    PendingError(u64, OperationError),
    PendingResults(Vec<(u64, OperationSelection)>, Vec<(u64, OperationError)>),
    PendingPause(u64, bool),
    PendingPauseAll(bool),
    /// Feed running operations' progress to their estimators and refresh the display.
    ProgressTick,
    /// Redraws the running searches in the operations panel.
    SearchProgressTick,
    PermanentlyDelete(Option<Entity>),
    Preview(Option<Entity>),
    /// Start reading the Git badges that refreshed tabs want
    ReadGitBadges,
    ReloadMimeAppCache,
    ReorderTab(ReorderEvent),
    RescanRecents,
    RescanTrash,
    TrashStateLoaded {
        request: u64,
        result: Result<bool, String>,
    },
    RemoveFromRecents(Option<Entity>),
    Rename(Option<Entity>),
    ReplaceResult(ReplaceResult),
    RestoreFromTrash(Option<Entity>),
    SaveSortNames,
    /// Scrolls the tab of this pane by a tenth of the speed, a tick of its auto-scroll
    ScrollTab(Entity, i16),
    SearchActivate,
    SearchClear,
    SearchInput(String),
    SetShowDetails(bool),
    SetShowRecents(bool),
    SetTypeToSearch(TypeToSearch),
    SetSearchMemory(u16),
    SetSearchContents(bool),
    SetUseDesktopIndex(bool),
    SetVerifyCopies(bool),
    SystemThemeModeChange,
    Size(window::Id, Size),
    /// Turns marking the differences between the panes of a split view on or off
    SplitCompare,
    /// Compares the bytes of the files of the same name and size in the panes
    SplitCompareContents,
    /// Whether the bytes of a pair differ, `None` if they could not be read,
    /// from the byte comparison with this id
    SplitContentsCompared(u64, compare::Pair, Option<bool>),
    /// The byte comparison with this id has compared every pair or was cancelled
    SplitContentsDone(u64),
    /// Selects in both panes the entries that differ from the other pane's
    SplitSelectChanged,
    /// Previews copying the selected differences of the focused pane into the
    /// other pane's folder, which its confirmation starts
    SplitSyncPreview,
    /// Focuses the pane of a split view showing this tab
    SplitFocus(Entity),
    /// Focuses the pane of a split view without the focus
    SplitFocusOther,
    /// Shows the selected folder of this tab, or its own folder, in the other pane
    SplitOpenOpposite(Option<Entity>),
    /// Swaps the sides of the two panes; the focus stays with its tab
    SplitSwap,
    /// Shows a second pane, or closes the pane without the focus
    SplitToggle,
    TabActivate(Entity),
    TabNext,
    TabPrev,
    /// Closes a pane, and its tab unless that is split
    TabClose(Option<Entity>),
    /// Closes the tab that shows this pane, with both panes of a split view
    TabCloseAllPanes(Entity),
    TabConfig(TabConfig),
    TabMessage(Option<Entity>, tab::Message),
    TabNew,
    TabRescan(
        Entity,
        Location,
        Option<Box<Item>>,
        Vec<Item>,
        Option<Vec<PathBuf>>,
    ),
    TabView(Option<Entity>, tab::View),
    TimeConfigChange(TimeConfig),
    ToggleContextPage(ContextPage),
    ToggleColumn(HeadingOptions),
    ToggleExactSizes,
    ToggleFoldersFirst,
    ToggleShowHidden,
    Undo(usize),
    UndoTrash(widget::ToastId, Arc<[PathBuf]>),
    UndoTrashStart(Vec<TrashItem>),
    WindowClose,
    WindowCloseRequested(window::Id),
    WindowMaximize(window::Id, bool),
    WindowNew,
    ZoomDefault(Option<Entity>),
    ZoomIn(Option<Entity>),
    ZoomOut(Option<Entity>),
    DndHoverLocTimeout(Location),
    DndHoverTabTimeout(Entity),
    DndEnterNav(Entity),
    DndExitNav,
    DndEnterTab(Entity, Vec<String>),
    DndExitTab,
    DndDropTab(Entity, Option<ClipboardPaste>, DndAction),
    DndDropNav(Entity, Option<ClipboardPaste>, DndAction),
    Recents,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    OutputEvent(OutputEvent, WlOutput),
    Cosmic(app::Action),
    None,
    Surface(surface::Action<Message>),
    CutPaths(Vec<PathBuf>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextPage {
    About,
    EditHistory,
    NetworkDrive,
    Preview(Option<Entity>, PreviewKind),
    Settings,
}

/// Outcome of testing one archive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TestVerdict {
    Passed,
    Failed,
    /// The test could not tell: cancelled, not testable, unreadable or without its password
    Incomplete,
}

#[derive(Clone, Debug)]
struct ArchiveTest {
    path: PathBuf,
    verdict: TestVerdict,
    reason: Option<String>,
}

impl ArchiveTest {
    fn text(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        let name = name.to_string_lossy().into_owned();
        let verdict = match self.verdict {
            TestVerdict::Passed => fl!("test-passed", name = name),
            TestVerdict::Failed => fl!("test-failed", name = name),
            TestVerdict::Incomplete => fl!("test-incomplete", name = name),
        };
        match &self.reason {
            Some(reason) => format!("{verdict}\n{reason}"),
            None => verdict,
        }
    }
}

/// Whether the ZIP password and its confirmation differ, which blocks creating the archive.
/// Other types are not encrypted, so what was typed for a ZIP does not matter to them.
fn passwords_differ(archive_type: ArchiveType, password: &Password, confirm: &Password) -> bool {
    archive_type == ArchiveType::Zip && password != confirm
}

/// Whether `to` is one of the folders `paths` or inside one, where a copy or move would
/// put a folder into itself. Symbolic links to `to` and on the way to it are followed;
/// a path that is itself a link stays the link, which can go into its own target.
fn into_itself(paths: &[PathBuf], to: &Path) -> bool {
    let to = fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    paths.iter().any(|path| {
        let path = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => {
                fs::canonicalize(parent).map_or_else(|_| path.clone(), |parent| parent.join(name))
            }
            _ => path.clone(),
        };
        to.starts_with(path)
    })
}

#[derive(Clone, Debug)]
pub enum DialogPage {
    Compress {
        paths: Box<[PathBuf]>,
        to: PathBuf,
        name: String,
        archive_type: ArchiveType,
        level: CompressionLevel,
        threads: CompressionThreads,
        password: Password,
        /// The password typed again; creation waits until both match
        confirm: Password,
    },
    EmptyTrash,
    FailedOperation(u64),
    FailedOperations(Vec<u64>),
    /// Verdicts of the archive tests with these operation ids
    TestResults(Vec<u64>),
    ExtractPassword {
        id: u64,
        password: Password,
    },
    MountError {
        mounter_key: MounterKey,
        item: MounterItem,
        error: String,
    },
    NetworkAuth {
        mounter_key: MounterKey,
        uri: String,
        auth: MounterAuth,
        auth_tx: mpsc::Sender<MounterAuth>,
    },
    NetworkError {
        mounter_key: MounterKey,
        uri: String,
        error: String,
    },
    NewItem {
        parent: PathBuf,
        name: String,
        dir: bool,
    },
    RunContextAction {
        action: usize,
        paths: Box<[PathBuf]>,
    },
    OpenWith {
        path: PathBuf,
        mime: mime_guess::Mime,
        selected: usize,
        store_opt: Option<Arc<MimeApp>>,
        search_app_name: String,
        always: bool,
    },
    PermanentlyDelete {
        paths: Box<[PathBuf]>,
    },
    DeleteTrash {
        items: Vec<TrashItem>,
    },
    ChangeSidebarLabel {
        favorite: Favorite,
        label: String,
    },
    /// Names a search to keep in the sidebar, or renames the kept search `replace`
    SaveSearch {
        search: SavedSearch,
        replace: Option<SavedSearch>,
    },
    RenameItem {
        from: PathBuf,
        parent: PathBuf,
        name: String,
        dir: bool,
    },
    Replace {
        from: Box<Item>,
        to: Box<Item>,
        from_link_target: Option<PathBuf>,
        to_link_target: Option<PathBuf>,
        multiple: bool,
        apply_to_all: bool,
        conflict_count: usize,
        tx: mpsc::Sender<ReplaceResult>,
    },
    SetExecutableAndLaunch {
        path: PathBuf,
    },
    FavoritePathError {
        path: PathBuf,
    },
    /// Progress of the byte comparison of the split view, which closing cancels
    CompareContents,
    /// A one-way copy between the panes of the split view, made once confirmed
    SyncPreview(compare::SyncPlan),
}

pub struct DialogPages {
    pages: VecDeque<DialogPage>,
}

impl Default for DialogPages {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogPages {
    pub const fn new() -> Self {
        Self {
            pages: VecDeque::new(),
        }
    }

    pub fn front(&self) -> Option<&DialogPage> {
        self.pages.front()
    }

    pub fn front_mut(&mut self) -> Option<&mut DialogPage> {
        self.pages.front_mut()
    }

    pub fn push_back(&mut self, page: DialogPage) -> Task<Message> {
        let task = if self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(true)))
        } else {
            Task::none()
        };
        self.pages.push_back(page);
        task
    }

    pub fn push_front(&mut self, page: DialogPage) -> Task<Message> {
        let task = if self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(true)))
        } else {
            Task::none()
        };
        self.pages.push_front(page);
        task
    }

    #[must_use]
    pub fn pop_front(&mut self) -> Option<(DialogPage, Task<Message>)> {
        let page = self.pages.pop_front()?;
        let task = if self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(false)))
        } else {
            Task::none()
        };
        Some((page, task))
    }

    pub fn update_front(&mut self, page: DialogPage) {
        if !self.pages.is_empty() {
            self.pages[0] = page;
        }
    }

    /// Removes the pages that `remove` picks.
    pub fn remove_where(&mut self, remove: impl Fn(&DialogPage) -> bool) -> Task<Message> {
        let had_pages = !self.pages.is_empty();
        self.pages.retain(|page| !remove(page));
        if had_pages && self.pages.is_empty() {
            Task::done(cosmic::Action::App(Message::DesktopDialogs(false)))
        } else {
            Task::none()
        }
    }
}

/// A running byte comparison of the files of equal size of the split view.
#[derive(Debug)]
struct ContentRun {
    id: u64,
    /// Set to stop reading; results arriving after it are dropped
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// The number of pairs to compare
    total: usize,
    /// The number of pairs compared so far
    done: usize,
}

pub struct FavoriteIndex(usize);

/// Index in [`Config::saved_searches`] of a sidebar row
pub struct SavedSearchIndex(usize);

pub struct MounterData(MounterKey, MounterItem);

#[derive(Clone, Debug)]
pub enum WindowKind {
    Desktop(Entity),
    DesktopViewOptions,
    Dialogs(widget::Id),
    FileDialog(Option<Box<[PathBuf]>>),
    Preview(Option<Entity>, PreviewKind),
}

pub struct WatcherWrapper {
    watcher_opt: Option<Debouncer<RecommendedWatcher, RecommendedCache>>,
}

impl Clone for WatcherWrapper {
    fn clone(&self) -> Self {
        Self { watcher_opt: None }
    }
}

impl fmt::Debug for WatcherWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatcherWrapper").finish()
    }
}

impl PartialEq for WatcherWrapper {
    fn eq(&self, _other: &Self) -> bool {
        false
    }
}

struct Window {
    kind: WindowKind,
    modifiers: Modifiers,
}

impl Window {
    fn new(kind: WindowKind) -> Self {
        Self {
            kind,
            modifiers: Modifiers::empty(),
        }
    }
}

pub struct App {
    core: Core,
    about: About,
    nav_bar_context_id: segmented_button::Entity,
    nav_model: segmented_button::SingleSelectModel,
    trash_is_empty: bool,
    trash_state_request: u64,
    trash_state_last_success: u64,
    tab_model: Tabs,
    config_handler: Option<cosmic_config::Config>,
    state_handler: Option<cosmic_config::Config>,
    config: Config,
    state: State,
    mode: Mode,
    app_themes: Vec<String>,
    compio_tx: mpsc::Sender<Pin<Box<dyn Future<Output = ()> + Send>>>,
    context_page: ContextPage,
    dialog_pages: DialogPages,
    dialog_text_input: widget::Id,
    key_binds: HashMap<KeyBind, Action>,
    margin: FxHashMap<window::Id, (f32, f32, f32, f32)>,
    mime_app_cache: MimeAppCache,
    modifiers: Modifiers,
    mounter_items: FxHashMap<MounterKey, MounterItems>,
    places: Arc<Places>,
    must_save_sort_names: bool,
    network_drive_connecting: Option<(MounterKey, String)>,
    network_drive_input: String,
    #[cfg(feature = "notify")]
    notification_opt: Option<Arc<std::sync::Mutex<notify_rust::NotificationHandle>>>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    overlap: FxHashMap<String, (window::Id, Rectangle)>,
    pending_operation_id: u64,
    pending_operations: BTreeMap<u64, (Operation, Controller)>,
    progress_operations: BTreeSet<u64>,
    progress_trackers: BTreeMap<u64, ProgressTracker>,
    complete_operations: BTreeMap<u64, Operation>,
    failed_operations: BTreeMap<u64, (Operation, (f32, ControllerStatus), String)>,
    /// Jobs suspended at a password prompt, with their progress at that point.
    waiting_for_password: BTreeMap<u64, (Operation, f32)>,
    archive_tests: BTreeMap<u64, ArchiveTest>,
    /// Archive tests whose verdicts have not been put in a dialog yet
    unshown_tests: BTreeSet<u64>,
    scrollable_id: widget::Id,
    /// The byte comparison of the split view, while it runs
    content_run: Option<ContentRun>,
    /// The id of the next byte comparison
    content_run_id: u64,
    /// Whether the bytes of compared pairs of files of equal size differ
    content_verdicts: compare::Verdicts,
    /// The scrollable of the second pane; the first uses `scrollable_id`
    split_scrollable_id: widget::Id,
    search_id: widget::Id,
    size: Option<Size>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    layer_sizes: FxHashMap<window::Id, Size>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    surface_ids: FxHashMap<WlOutput, WindowId>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    surface_names: FxHashMap<WindowId, String>,
    templates: Templates,
    toasts: widget::toaster::Toasts<Message>,
    watcher_opt: Option<(
        Debouncer<RecommendedWatcher, RecommendedCache>,
        FxHashSet<PathBuf>,
    )>,
    windows: FxHashMap<window::Id, Window>,
    nav_dnd_hover: Option<(Location, Instant)>,
    tab_dnd_hover: Option<(Entity, Instant)>,
    type_select_prefix: String,
    type_select_last_key: Option<Instant>,
    nav_drag_id: DragId,
    tab_drag_id: DragId,
    /// The tab that scrolls by itself, while a selection or files are dragged near its
    /// edge, and its speed in tenths
    auto_scroll: Option<(Entity, i16)>,
    /// Tabs refreshed since their Git badges were last read
    git_wanted: FxHashSet<Entity>,
    git_reading: bool,
    file_dialog_opt: Option<Dialog<Message>>,
    clipboard_cache: ClipboardCache,
}

/// The offered sizes of [`Config::search_memory_mb`].
const SEARCH_MEMORY_MB: [u16; 7] = [0, 16, 32, 64, 128, 256, 512];

fn search_memory_label(megabytes: u16) -> String {
    match megabytes {
        0 => fl!("search-memory-off"),
        _ => fl!("search-memory-size", megabytes = megabytes),
    }
}

impl App {
    /// Returns true if the clipboard cache contains pasteable content
    fn clipboard_has_content(&self) -> bool {
        !matches!(self.clipboard_cache, ClipboardCache::Empty)
    }

    fn push_dialog(&mut self, page: DialogPage, focus_id: Option<widget::Id>) -> Task<Message> {
        let t = self.dialog_pages.push_back(page);
        if let Some(focus_id) = focus_id {
            Task::batch([t, focus(focus_id)])
        } else {
            t
        }
    }

    fn open_file(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        let mut tasks = Vec::new();

        // Associate all paths to its MIME type
        // This allows handling paths as groups if possible, such as launching a single video
        // player that is passed every path.
        let mut groups: FxHashMap<Mime, Vec<PathBuf>> = FxHashMap::default();
        for path in paths {
            let mime = mime_icon::mime_for_path(path, None, false);
            groups
                .entry(mime)
                .or_default()
                .push(path.as_ref().to_owned());
        }

        'outer: for (mime, paths) in groups {
            log::debug!("Attempting to launch app\n\tfor: {mime}\n\twith: {paths:?}");

            // First launch apps that can be launched directly
            if mime == "application/x-desktop" {
                #[cfg(feature = "desktop")]
                {
                    // Try opening desktop application
                    Self::launch_desktop_entries(&paths);
                    continue;
                }
            } else if mime == "application/x-executable" || mime == "application/vnd.appimage" {
                // Try opening executable
                for path in paths {
                    let mut command = std::process::Command::new(&path);
                    match spawn_detached(&mut command) {
                        Ok(()) => {}
                        Err(err) => match err.kind() {
                            io::ErrorKind::PermissionDenied => {
                                // If permission is denied, try marking as executable, then running
                                tasks.push(self.push_dialog(
                                    DialogPage::SetExecutableAndLaunch { path },
                                    Some(SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID.clone()),
                                ));
                            }
                            _ => {
                                log::warn!("failed to execute {}: {}", path.display(), err);
                            }
                        },
                    }
                }
                continue;
            }

            // Try mime apps, which should be faster than xdg-open
            if self.launch_from_mime_cache(&mime, &mime, &paths) {
                continue;
            }

            let package = mime_app::is_package(&mime);
            if let Some(mime_sub_classes) = mime_icon::parent_mime_types(&mime) {
                // What opens the format a package is built on does not install it
                for sub_class in mime_sub_classes
                    .into_iter()
                    .filter(|sub_class| !package || mime_app::is_package(sub_class))
                {
                    if self.launch_from_mime_cache(&sub_class, &mime, &paths) {
                        continue 'outer;
                    }
                }
            }

            // For an archive xdg-open could come back to Astrofarer, and for a package it could
            // start something that is no installer, so ask for an application
            #[cfg(feature = "desktop")]
            if package || crate::archive::SUPPORTED_ARCHIVE_TYPES.contains(&mime.essence_str()) {
                for path in paths {
                    let page = self.open_with_page(path, mime.clone());
                    tasks.push(self.push_dialog(page, Some(CONFIRM_OPEN_WITH_BUTTON_ID.clone())));
                }
                tasks.push(widget::text_input::focus(self.dialog_text_input.clone()));
                continue;
            }

            // Fall back to using open crate
            for path in paths {
                match open::that_detached(&path) {
                    Ok(()) => {
                        if self.config.show_recents {
                            let _ = recently_used_xbel::update_recently_used(
                                &path,
                                Self::APP_ID.to_string(),
                                "astrofarer".to_string(),
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!("failed to open {}: {}", path.display(), err);
                    }
                }
            }
        }

        Task::batch(tasks)
    }

    #[cfg(feature = "desktop")]
    fn launch_desktop_entries(paths: &[impl AsRef<Path>]) {
        use cosmic::desktop::fde::DesktopEntry;
        let locales = cosmic::desktop::fde::get_languages_from_env();

        for path in paths.iter().map(AsRef::as_ref) {
            match DesktopEntry::from_path::<&str>(path, None) {
                Ok(entry) => match entry.exec() {
                    Some(exec) => {
                        match mime_app::exec_to_command(
                            exec,
                            entry.name(&locales).as_deref().unwrap_or_default(),
                            Some(path),
                            &[] as &[&str; 0],
                        ) {
                            Some(commands) => {
                                let cwd_opt = entry.desktop_entry("Path");

                                for mut command in commands {
                                    if let Some(cwd) = cwd_opt {
                                        command.current_dir(cwd);
                                    }

                                    if let Err(err) = spawn_detached(&mut command) {
                                        log::warn!("failed to execute {}: {}", path.display(), err);
                                    }
                                }
                            }
                            None => {
                                log::warn!(
                                    "failed to parse {}: invalid Desktop Entry/Exec",
                                    path.display()
                                );
                            }
                        }
                    }
                    None => {
                        log::warn!(
                            "failed to parse {}: missing Desktop Entry/Exec",
                            path.display()
                        );
                    }
                },
                Err(err) => {
                    log::warn!("failed to parse {}: {}", path.display(), err);
                }
            }
        }
    }

    fn open_with_page(&self, path: PathBuf, mime: Mime) -> DialogPage {
        DialogPage::OpenWith {
            path,
            mime,
            selected: 0,
            store_opt: "x-scheme-handler/mime"
                .parse::<Mime>()
                .ok()
                .and_then(|mime| self.mime_app_cache.get(&mime).first().cloned()),
            search_app_name: String::new(),
            always: false,
        }
    }

    /// Launches an application registered for `registered` to open `paths`, files of type
    /// `mime` or of a type derived from it.
    fn launch_from_mime_cache<P>(&self, registered: &Mime, mime: &Mime, paths: &[P]) -> bool
    where
        P: std::fmt::Debug + AsRef<Path> + AsRef<std::ffi::OsStr>,
    {
        let apps = self.mime_app_cache.get(registered);
        for app in apps
            .iter()
            .filter(|app| app.opens_directly(registered, mime))
        {
            let Some(commands) = app.command(paths) else {
                continue;
            };
            let len = commands.len();
            let mut launched = false;

            for (i, mut command) in commands.into_iter().enumerate() {
                match spawn_detached(&mut command) {
                    Ok(()) => launched = true,
                    Err(err) => {
                        // More than one command: The app doesn't support lists of paths so each command
                        // is associated with one instance
                        //
                        // One command: Attempted to launch one app with multiple paths
                        let path = if len > 1 {
                            format!("{:?}", paths.get(i))
                        } else {
                            format!("{paths:?}")
                        };
                        log::warn!("failed to open {:?} with {:?}: {}", path, app.id, err);
                    }
                }
            }

            if launched {
                if self.config.show_recents {
                    for path in paths {
                        let _ = recently_used_xbel::update_recently_used(
                            &path.into(),
                            Self::APP_ID.to_string(),
                            "astrofarer".to_string(),
                            None,
                        );
                    }
                }
                return true;
            }
        }

        // No app matched for mimes and paths
        false
    }

    #[cfg(feature = "desktop")]
    fn exec_entry_action(entry: &cosmic::desktop::DesktopEntryData, action: usize) {
        if let Some(action) = entry.desktop_actions.get(action) {
            // Largely copied from COSMIC app library
            let mut exec = shlex::Shlex::new(&action.exec);
            match exec.next() {
                Some(cmd) if !cmd.contains('=') => {
                    let mut proc = tokio::process::Command::new(cmd);
                    proc.args(exec.filter(|arg| !arg.starts_with('%')));
                    let _ = proc.spawn();
                }
                _ => (),
            }
        } else {
            log::warn!(
                "Invalid actions index `{action}` for desktop entry {}",
                entry.name
            );
        }
    }

    fn destination_selection_dialog(
        &mut self,
        paths: &[impl AsRef<Path>],
        on_result: impl Fn(DialogResult) -> Message + 'static,
        title: impl Into<String>,
        accept_label: impl AsRef<str>,
    ) -> Task<Message> {
        if let Some(destination) = paths
            .first()
            .and_then(|first| first.as_ref().parent())
            .map(Path::to_path_buf)
        {
            let mut tasks = Vec::new();
            if let Some(old_dialog) = self.file_dialog_opt.take() {
                let old_id = old_dialog.window_id();
                self.windows.remove(&old_id);
                tasks.push(window::close(old_id));
            }
            let (mut dialog, dialog_task) = Dialog::new(
                DialogSettings::new()
                    .kind(DialogKind::OpenFolder)
                    .path(destination),
                Message::FileDialogMessage,
                on_result,
            );
            let set_title_task = dialog.set_title(title);
            dialog.set_accept_label(accept_label);
            self.windows.insert(
                dialog.window_id(),
                Window::new(WindowKind::FileDialog(Some(
                    paths.iter().map(|x| x.as_ref().to_path_buf()).collect(),
                ))),
            );
            self.file_dialog_opt = Some(dialog);
            tasks.push(set_title_task);
            tasks.push(dialog_task);
            Task::batch(tasks)
        } else {
            Task::none()
        }
    }

    fn extract_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.destination_selection_dialog(
            paths,
            Message::ExtractToResult,
            fl!("extract-to-title"),
            fl!("extract-here"),
        )
    }

    /// The paths that a dialog for a destination was opened for and the folder chosen in it,
    /// unless it was cancelled.
    fn take_dialog_destination(
        &mut self,
        result: DialogResult,
    ) -> Option<(Box<[PathBuf]>, PathBuf)> {
        let file_dialog = self.file_dialog_opt.take()?;
        let DialogResult::Open(chosen) = result else {
            return None;
        };
        let window = self.windows.remove(&file_dialog.window_id())?;
        let WindowKind::FileDialog(paths) = window.kind else {
            return None;
        };
        Some((paths?, chosen.into_iter().next()?))
    }

    fn move_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.destination_selection_dialog(
            paths,
            Message::MoveToResult,
            fl!("move-to-title"),
            fl!("move-to-button-label"),
        )
    }

    fn copy_to(&mut self, paths: &[impl AsRef<Path>]) -> Task<Message> {
        self.destination_selection_dialog(
            paths,
            Message::CopyToResult,
            fl!("copy-to-title"),
            fl!("copy-to-button-label"),
        )
    }

    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    fn handle_overlap(&mut self) {
        let mut overlaps: FxHashMap<_, _> = self
            .windows
            .keys()
            .map(|k| (*k, (0., 0., 0., 0.)))
            .collect();
        let mut sorted_overlaps: Box<[_]> = self.overlap.values().collect();
        sorted_overlaps
            .sort_by(|a, b| (b.1.width * b.1.height).total_cmp(&(a.1.width * b.1.height)));

        for (w_id, overlap) in sorted_overlaps {
            let Some((bl, br, tl, tr, size)) = self.layer_sizes.get(w_id).map(|s| {
                (
                    Rectangle::new(
                        Point::new(0., s.height / 2.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    Rectangle::new(
                        Point::new(s.width / 2., s.height / 2.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    Rectangle::new(Point::new(0., 0.), Size::new(s.width / 2., s.height / 2.)),
                    Rectangle::new(
                        Point::new(s.width / 2., 0.),
                        Size::new(s.width / 2., s.height / 2.),
                    ),
                    *s,
                )
            }) else {
                continue;
            };
            let tl = tl.intersects(overlap);
            let tr = tr.intersects(overlap);
            let bl = bl.intersects(overlap);
            let br = br.intersects(overlap);
            let Some((top, left, bottom, right)) = overlaps.get_mut(w_id) else {
                continue;
            };
            if tl && tr {
                *top += overlap.height;
            }
            if tl && bl {
                *left += overlap.width;
            }
            if bl && br {
                *bottom += overlap.height;
            }
            if tr && br {
                *right += overlap.width;
            }

            let min_dim =
                if overlap.width / size.width.max(1.) > overlap.height / size.height.max(1.) {
                    (0., overlap.height)
                } else {
                    (overlap.width, 0.)
                };
            // just one quadrant with overlap
            if tl && !(tr || bl) {
                *top += min_dim.1;
                *left += min_dim.0;
            }
            if tr && !(tl || br) {
                *top += min_dim.1;
                *right += min_dim.0;
            }
            if bl && !(br || tl) {
                *bottom += min_dim.1;
                *left += min_dim.0;
            }
            if br && !(bl || tr) {
                *bottom += min_dim.1;
                *right += min_dim.0;
            }
        }
        self.margin = overlaps;
    }

    fn open_tab_entity(
        &mut self,
        location: Location,
        activate: bool,
        selection_paths: Option<Vec<PathBuf>>,
        scrollable_id: widget::Id,
        window_id: Option<window::Id>,
    ) -> (Entity, Task<Message>) {
        let mut tab = Tab::new(
            location.clone(),
            self.config.tab,
            self.config.thumb_cfg,
            Some(&self.state.sort_names),
            scrollable_id,
            window_id,
        );
        tab.mode = match self.mode {
            Mode::App => tab::Mode::App,
            Mode::Desktop => {
                tab.config.view = tab::View::Grid;
                tab::Mode::Desktop
            }
        };

        tab.set_places(&self.places);

        let entity = self.tab_model.insert(tab.title(), tab);

        let mut tasks = Vec::with_capacity(4);
        if activate {
            self.tab_model.activate(entity);
            self.split_sync();
            tasks.push(task::widget(unfocus()));
        }
        tasks.push(self.update_title());
        tasks.push(self.update_watcher());
        tasks.push(self.update_tab(entity, location, selection_paths));
        (entity, Task::batch(tasks))
    }

    fn open_tab(
        &mut self,
        location: Location,
        activate: bool,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        self.open_tab_entity(
            location,
            activate,
            selection_paths,
            self.scrollable_id.clone(),
            None,
        )
        .1
    }

    /// The split view of the shown tab.
    fn split_panes(&self) -> Option<Split> {
        self.tab_model.split()
    }

    /// Gives each pane of the shown tab the scrollable of its side. A pane that is not
    /// shown gives the second side's back, so it never scrolls the pane of another tab.
    fn split_sync(&mut self) {
        let split = self.split_panes();
        let entities: Vec<Entity> = self.tab_model.iter().collect();
        for entity in entities {
            let pane = split.and_then(|split| split.pane_of(entity));
            let unfocused = split.is_some_and(|split| split.other() == entity);
            let id = match pane {
                Some(0) => self.scrollable_id.clone(),
                Some(_) => self.split_scrollable_id.clone(),
                None => self.scrollable_id.clone(),
            };
            let Some(tab) = self.tab_model.data_mut::<Tab>(entity) else {
                continue;
            };
            tab.unfocused_pane = unfocused;
            if pane.is_some() || tab.scrollable_id == self.split_scrollable_id {
                tab.scrollable_id = id;
            }
        }
    }

    /// How the items of each pane differ from the other pane's, while the split
    /// view compares them. Only the listed items and the verdicts of byte
    /// comparisons already made are used; no file is read.
    fn split_differences(&self, split: Split) -> [Option<Rc<[Difference]>>; 2] {
        let tabs = split.panes.map(|pane| self.tab_model.data::<Tab>(pane));
        let differences = match tabs {
            [Some(left), Some(right)] if split.compare => compare::compare(
                (&left.location, left.items_opt().map_or(&[], Vec::as_slice)),
                (
                    &right.location,
                    right.items_opt().map_or(&[], Vec::as_slice),
                ),
                &self.content_verdicts,
            ),
            _ => None,
        };
        match differences {
            Some(differences) => differences.map(|side| Some(Rc::from(side))),
            None => [None, None],
        }
    }

    /// Starts comparing the bytes of the files of the same name and size in the
    /// panes of the split view whose bytes were not compared yet, showing its
    /// progress in a dialog that cancels it. The panes are compared from now on.
    fn split_compare_contents(&mut self) -> Task<Message> {
        if self.content_run.is_some() {
            return Task::none();
        }
        let Some(split) = self.tab_model.edit_split(|split| split.compare = true) else {
            return Task::none();
        };
        let [Some(left), Some(right)] = split.panes.map(|pane| self.tab_model.data::<Tab>(pane))
        else {
            return Task::none();
        };
        let Some(mut pairs) = compare::ambiguous_pairs(
            (&left.location, left.items_opt().map_or(&[], Vec::as_slice)),
            (
                &right.location,
                right.items_opt().map_or(&[], Vec::as_slice),
            ),
        ) else {
            return Task::none();
        };
        pairs.retain(|pair| !self.content_verdicts.contains_key(pair));
        if pairs.is_empty() {
            return Task::none();
        }
        let id = self.content_run_id;
        self.content_run_id += 1;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.content_run = Some(ContentRun {
            id,
            cancel: cancel.clone(),
            total: pairs.len(),
            done: 0,
        });
        let compare = cosmic::Task::stream(stream::channel(
            16,
            move |mut output: futures::channel::mpsc::Sender<Message>| async move {
                let (tx, mut rx) = mpsc::channel(16);
                let reading = tokio::task::spawn_blocking(move || {
                    compare::compare_contents(pairs, &cancel, |pair, verdict| {
                        tx.blocking_send((pair, verdict)).is_ok()
                    });
                });
                while let Some((pair, verdict)) = rx.recv().await {
                    if output
                        .send(Message::SplitContentsCompared(id, pair, verdict))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                drop(rx);
                let _ = reading.await;
                let _ = output.send(Message::SplitContentsDone(id)).await;
            },
        ))
        .map(cosmic::Action::App);
        Task::batch([
            self.dialog_pages.push_back(DialogPage::CompareContents),
            compare,
        ])
    }

    /// Cancels the byte comparison, if one runs, and closes its dialog. The
    /// pairs compared so far keep their verdicts; the rest stay unread.
    fn stop_content_compare(&mut self) -> Task<Message> {
        if let Some(run) = self.content_run.take() {
            run.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.dialog_pages
            .remove_where(|page| matches!(page, DialogPage::CompareContents))
    }

    /// Ends the comparison of a split view that was closed or no longer compares. The
    /// verdicts go with the last split view that shows them.
    fn stop_split_comparison(&mut self) -> Task<Message> {
        if !self.tab_model.comparing() {
            self.content_verdicts.clear();
        }
        self.stop_content_compare()
    }

    /// Selects in each pane of the split view the entries that differ from the
    /// other pane's: found there only, newer, or of other size or bytes. The
    /// panes are compared from now on, so the selection shows why.
    fn split_select_changed(&mut self) {
        let Some(split) = self.tab_model.edit_split(|split| split.compare = true) else {
            return;
        };
        let differences = self.split_differences(split);
        for (entity, differences) in split.panes.into_iter().zip(differences) {
            let (Some(tab), Some(differences)) =
                (self.tab_model.data_mut::<Tab>(entity), differences)
            else {
                continue;
            };
            tab.select_where(|i, _| differences.get(i).is_some_and(|d| d.any()));
        }
    }

    /// Previews a one-way copy of the selected entries of the focused pane that
    /// differ from the other pane's into the other pane's folder, or says that
    /// none differ. Nothing is copied until the preview is confirmed, and
    /// nothing is ever deleted. The panes are compared from now on.
    fn split_sync_preview(&mut self) -> Task<Message> {
        let Some(split) = self.tab_model.edit_split(|split| split.compare = true) else {
            return Task::none();
        };
        let [Some(from), Some(to)] = [split.panes[split.focused], split.other()]
            .map(|pane| self.tab_model.data::<Tab>(pane))
        else {
            return Task::none();
        };
        let plan = compare::sync_plan(
            (&from.location, from.items_opt().map_or(&[], Vec::as_slice)),
            (&to.location, to.items_opt().map_or(&[], Vec::as_slice)),
            &self.content_verdicts,
            |item| item.state.selected,
            |source, to| into_itself(&[source.to_path_buf()], to),
        );
        match plan {
            Some(plan) if !plan.entries.is_empty() => {
                self.dialog_pages.push_back(DialogPage::SyncPreview(plan))
            }
            _ => self
                .toasts
                .push(widget::toaster::Toast::new(fl!("sync-nothing")))
                .map(cosmic::Action::App),
        }
    }

    /// Both panes of the split view side by side. A press in the pane without
    /// the focus focuses it before the press is handled. The focused pane has a
    /// thick accent outline; the other a thin divider and a muted selection.
    fn split_view(&self, split: Split) -> Element<'_, Message> {
        let mut row = widget::row::with_capacity(2).spacing(theme::spacing().space_xxxs);
        let differences = self.split_differences(split);
        for ((pane, entity), differences) in split.panes.into_iter().enumerate().zip(differences) {
            let Some(tab) = self.tab_model.data::<Tab>(entity) else {
                continue;
            };
            let focused = pane == split.focused;
            let tab_view = tab
                .view_compared(
                    &self.key_binds,
                    &self.modifiers,
                    self.clipboard_has_content(),
                    &self.config.context_actions,
                    &self.templates,
                    differences,
                )
                .map(move |message| Message::TabMessage(Some(entity), message));
            let pane_view = widget::container(PaneFocus::new(
                tab_view,
                (!focused).then_some(Message::SplitFocus(entity)),
            ))
            .padding(2)
            .width(Length::Fill)
            .height(Length::Fill)
            .class(theme::Container::custom(move |theme| {
                let cosmic = theme.cosmic();
                let (color, width) = if focused {
                    (cosmic.accent_color(), 2.0)
                } else {
                    (cosmic.bg_divider(), 1.0)
                };
                widget::container::Style {
                    border: iced::Border {
                        color: color.into(),
                        width,
                        radius: cosmic.radius_s().into(),
                    },
                    ..Default::default()
                }
            }));
            row = row.push(pane_view);
        }
        row.into()
    }

    /// Scrolls the pane of `entity` to where its tab was left.
    fn restore_scroll(&self, entity: Entity) -> Task<Message> {
        match self.tab_model.data::<Tab>(entity) {
            Some(tab) => {
                let scroll = tab.scroll_opt.unwrap_or_default();
                scrollable::scroll_to(
                    tab.scrollable_id.clone(),
                    AbsoluteOffset {
                        x: Some(scroll.x),
                        y: Some(scroll.y),
                    },
                )
            }
            None => Task::none(),
        }
    }

    /// Opens a second pane at the active tab's location, or closes the pane
    /// without the focus; the focused pane stays where it is.
    fn split_toggle(&mut self) -> Task<Message> {
        if !matches!(self.mode, Mode::App) {
            return Task::none();
        }
        if let Some(split) = self.split_panes() {
            self.tab_model.remove(split.other());
            let active = self.tab_model.active();
            return Task::batch([
                self.stop_split_comparison(),
                self.update(Message::TabActivate(active)),
                self.update_watcher(),
            ]);
        }
        let active = self.tab_model.active();
        match self
            .tab_model
            .data::<Tab>(active)
            .map(|tab| tab.location.clone())
        {
            Some(location) => self.split_open(location),
            None => Task::none(),
        }
    }

    /// Opens a second pane at `location` beside the active tab, which keeps the focus.
    fn split_open(&mut self, location: Location) -> Task<Message> {
        let active = self.tab_model.active();
        let (other, task) = self.open_tab_entity(
            location,
            false,
            None,
            self.split_scrollable_id.clone(),
            None,
        );
        self.tab_model.join(active, other);
        self.split_sync();
        Task::batch([
            task,
            self.restore_scroll(active),
            self.restore_scroll(other),
        ])
    }

    /// Moves the focus to the pane of `entity` in the split view.
    fn split_focus(&mut self, entity: Entity) -> Task<Message> {
        if !self
            .split_panes()
            .is_some_and(|split| split.pane_of(entity).is_some())
            || self.tab_model.is_active(entity)
        {
            return Task::none();
        }
        self.tab_model.activate(entity);
        self.split_sync();
        if let Some(tab) = self.tab_model.data::<Tab>(entity) {
            self.activate_nav_model_location(&tab.location.clone());
        }
        self.update_title()
    }

    /// Swaps the sides of the panes. The focus moves with its tab, so the same
    /// selection stays focused.
    fn split_swap(&mut self) -> Task<Message> {
        let Some(split) = self.tab_model.edit_split(Split::swap) else {
            return Task::none();
        };
        let [left, right] = split.panes;
        // Each side keeps its scrollable, so both are scrolled to their new tab's position
        self.split_sync();
        Task::batch([self.restore_scroll(left), self.restore_scroll(right)])
    }

    /// Shows the first selected folder of the tab of `entity_opt`, or its own
    /// folder when no folder is selected, in the other pane, opening that pane
    /// when the window is not split. The focus stays where it is.
    fn split_open_opposite(&mut self, entity_opt: Option<Entity>) -> Task<Message> {
        if !matches!(self.mode, Mode::App) {
            return Task::none();
        }
        let source = entity_opt.unwrap_or_else(|| self.tab_model.active());
        let Some(tab) = self.tab_model.data::<Tab>(source) else {
            return Task::none();
        };
        let location = self
            .selected_paths(Some(source))
            .find(|path| path.is_dir())
            .map_or_else(|| tab.location.clone(), Location::Path);
        self.split_open_beside(source, location)
    }

    /// Shows `location` in the pane beside that of `source`, opening that pane when the
    /// window is not split. The focus stays where it is.
    fn split_open_beside(&mut self, source: Entity, location: Location) -> Task<Message> {
        if !matches!(self.mode, Mode::App) {
            return Task::none();
        }
        let Some(split) = self.split_panes() else {
            if !self.tab_model.is_active(source) {
                return Task::none();
            }
            return self.split_open(location);
        };
        let Some(pane) = split.pane_of(source) else {
            return Task::none();
        };
        let target = split.panes[1 - pane];
        self.update(Message::TabMessage(
            Some(target),
            tab::Message::Location(location),
        ))
    }

    // This wrapper ensures that local folders use trash and remote folders permanently delete with a dialog
    fn delete(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Task<Message> {
        let mut dialog_paths = Vec::new();
        let mut trash_paths = Vec::new();

        for path in paths {
            let can_trash = match path.metadata() {
                Ok(metadata) => matches!(FsKind::new(&metadata), FsKind::Local),
                Err(err) => {
                    log::warn!("failed to get metadata for {}: {}", path.display(), err);
                    false
                }
            };
            if can_trash {
                trash_paths.push(path);
            } else {
                dialog_paths.push(path);
            }
        }

        let mut tasks = Vec::new();
        if !dialog_paths.is_empty() {
            tasks.push(self.update(Message::DialogPush(
                DialogPage::PermanentlyDelete {
                    paths: dialog_paths.into_boxed_slice(),
                },
                Some(PERMANENT_DELETE_BUTTON_ID.clone()),
            )));
        }
        if !trash_paths.is_empty() {
            tasks.push(self.operation(Operation::Delete { paths: trash_paths }));
        }
        Task::batch(tasks)
    }

    /// Give every pending operation's estimator its latest counts and status, and forget the
    /// estimators of operations that are gone.
    fn update_progress_trackers(&mut self) {
        self.progress_trackers
            .retain(|id, _| self.pending_operations.contains_key(id));
        for (id, (_, controller)) in &self.pending_operations {
            self.progress_trackers
                .entry(*id)
                .or_default()
                .update(&controller.snapshot(), controller.status());
        }
    }

    /// Whether what is shown of the pending operations can still change by itself. A pause
    /// settles only once the worker waits and its estimator has seen that.
    fn progress_is_changing(&self) -> bool {
        self.pending_operations.iter().any(|(id, (_, controller))| {
            !(controller.is_paused()
                && self
                    .progress_trackers
                    .get(id)
                    .is_some_and(ProgressTracker::is_paused))
        })
    }

    fn operation(&mut self, operation: Operation) -> Task<Message> {
        let id = self.pending_operation_id;
        let controller = Controller::default();
        let compio_tx = self.compio_tx.clone();

        self.pending_operation_id += 1;
        if operation.show_progress_notification() {
            self.progress_operations.insert(id);
        }
        self.pending_operations
            .insert(id, (operation.clone(), controller.clone()));

        // Use a task to send operations to the compio runtime thread.
        cosmic::Task::stream(cosmic::iced::stream::channel(4, move |msg_tx| async move {
            let (tx, rx) = tokio::sync::oneshot::channel();

            let msg_tx = Arc::new(tokio::sync::Mutex::new(msg_tx));

            let msg_tx_clone = msg_tx.clone();

            _ = compio_tx
                .send(Box::pin(async move {
                    let msg = match operation.perform(&msg_tx_clone, controller).await {
                        Ok(result_paths) => Message::PendingComplete(id, result_paths),
                        Err(err) => Message::PendingError(id, err),
                    };

                    _ = tx.send(msg);
                }))
                .await;

            if let Ok(msg) = rx.await {
                let _ = msg_tx.lock().await.send(msg).await;
            }
        }))
        .map(cosmic::Action::App)
    }

    /// Will join operations together into a single task that will return a single
    /// Message::PendingResults message when all operations are complete.
    fn join_operations(&mut self, operations: Vec<Operation>) -> Task<Message> {
        Task::batch(
            operations
                .into_iter()
                .map(|operation| self.operation(operation)),
        )
        .collect()
        .map(|messages| {
            let results = messages.into_iter().fold(
                Message::PendingResults(Vec::new(), Vec::new()),
                |mut acc, message| {
                    if let Message::PendingResults(completed, errors) = &mut acc {
                        match message {
                            cosmic::Action::App(Message::PendingComplete(id, selection)) => {
                                completed.push((id, selection));
                            }
                            cosmic::Action::App(Message::PendingError(id, err)) => {
                                errors.push((id, err));
                            }
                            _ => {}
                        }
                    }
                    acc
                },
            );
            cosmic::Action::App(results)
        })
    }

    fn handle_completed_operations(
        &mut self,
        completed: Vec<(u64, OperationSelection)>,
        op_sel: &mut OperationSelection,
    ) -> Task<Message> {
        let mut commands = Vec::with_capacity(4 * completed.len());
        for (id, op_sel_pending) in completed {
            op_sel.ignored.extend(op_sel_pending.ignored);
            if let Some((mut op, _)) = self.pending_operations.remove(&id) {
                op.report_verified(op_sel_pending.verified);
                if matches!(op, Operation::Copy { .. } | Operation::Move { .. }) {
                    self.invalidate_folder_sizes(&op_sel_pending.changed);
                } else {
                    self.invalidate_folder_sizes(&folder_size::changed_by(&op));
                    self.invalidate_folder_sizes(&op_sel_pending.selected);
                }
                // Show toast for some operations
                if let Some(description) = op.toast() {
                    if let Operation::Delete { ref paths } = op {
                        let paths: Arc<[PathBuf]> = Arc::from(paths.as_slice());
                        commands.push(
                            self.toasts
                                .push(
                                    widget::toaster::Toast::new(description)
                                        .action(fl!("undo"), move |tid| {
                                            Message::UndoTrash(tid, paths.clone())
                                        }),
                                )
                                .map(cosmic::Action::App),
                        );
                    } else {
                        commands.push(
                            self.toasts
                                .push(widget::toaster::Toast::new(description))
                                .map(cosmic::Action::App),
                        );
                    }
                }

                // If a favorite for a path has been renamed or moved, update it.
                if let Operation::Rename { ref from, ref to } = op {
                    if self.update_favorites([(from, to)].as_slice()) {
                        commands.push(self.update_config());
                    }
                } else if self.update_favorites(&op_sel_pending.moved) {
                    commands.push(self.update_config());
                }

                if matches!(op, Operation::RemoveFromRecents { .. }) {
                    commands.push(self.rescan_recents());
                }

                if let Operation::Verify { path, .. } = &op {
                    self.finish_test(id, path, TestVerdict::Passed, None);
                }

                if matches!(op, Operation::NewFromTemplate { .. })
                    && let Some(path) = op_sel_pending.selected.first()
                {
                    op = Operation::NewFile { path: path.clone() };
                }
                self.complete_operations.insert(id, op);
            } else {
                self.invalidate_folder_sizes(&op_sel_pending.selected);
            }
            op_sel.selected.extend(op_sel_pending.selected);
        }
        Task::batch(commands)
    }

    fn handle_operation_errors(
        &mut self,
        errors: Vec<(u64, OperationError)>,
        selection: &mut OperationSelection,
    ) -> Task<Message> {
        let mut tasks = Vec::new();
        let mut failed = Vec::new();
        for (id, mut err) in errors.into_iter() {
            if let Some((mut op, controller)) = self.pending_operations.remove(&id) {
                // A failed or cancelled operation may have done part of its work
                if matches!(op, Operation::Copy { .. } | Operation::Move { .. }) {
                    if let Some(partial) = err.selection.take() {
                        self.invalidate_folder_sizes(&partial.changed);
                        if self.update_favorites(&partial.moved) {
                            tasks.push(self.update_config());
                        }
                        if controller.is_cancelled() {
                            selection.ignored.extend(partial.ignored);
                            selection.selected.extend(partial.selected);
                        }
                    }
                } else {
                    self.invalidate_folder_sizes(&folder_size::changed_by(&op));
                }
                let test = match &op {
                    Operation::Verify { path, .. } => Some(path),
                    _ => None,
                };
                let status = if controller.is_cancelled()
                    && !matches!(err.kind, OperationErrorType::Unconfirmed(_))
                {
                    ControllerStatus::Cancelled
                } else {
                    ControllerStatus::Failed
                };
                let error_text = err.to_string();
                let history_error = if status == ControllerStatus::Cancelled {
                    match &err.kind {
                        OperationErrorType::LeftBehind { note, .. } => note.clone(),
                        _ => String::new(),
                    }
                } else {
                    error_text.clone()
                };
                self.progress_operations.remove(&id);
                match err.kind {
                    // A test has its verdict from cancelling, or is still waiting for one
                    OperationErrorType::PasswordRequired
                        if test.is_some() && !self.archive_tests.contains_key(&id) =>
                    {
                        self.waiting_for_password
                            .insert(id, (op, controller.progress()));
                        tasks.push(self.dialog_pages.push_back(DialogPage::ExtractPassword {
                            id,
                            password: Password::default(),
                        }));
                        continue;
                    }
                    _ if let Some(path) = test => {
                        let verdict = match err.kind {
                            OperationErrorType::Damaged(_) => TestVerdict::Failed,
                            _ => TestVerdict::Incomplete,
                        };
                        let reason = if controller.is_cancelled() {
                            fl!("test-cancelled")
                        } else {
                            error_text.clone()
                        };
                        self.finish_test(id, path, verdict, Some(reason));
                    }
                    // The user has to learn what stayed behind, even after cancelling
                    OperationErrorType::LeftBehind { .. } | OperationErrorType::Unconfirmed(_) => {
                        failed.push(id);
                    }
                    // Only show dialog if not cancelled
                    _ if controller.is_cancelled() => {}
                    OperationErrorType::Generic(_)
                    | OperationErrorType::Damaged(_)
                    | OperationErrorType::PasswordRequired => {
                        failed.push(id);
                    }
                    OperationErrorType::ExtractPasswordRequired(resume) => {
                        let Operation::Extract { progress, .. } = &mut op else {
                            unreachable!();
                        };
                        *progress = resume;
                        self.waiting_for_password
                            .insert(id, (op, controller.progress()));
                        tasks.push(self.dialog_pages.push_back(DialogPage::ExtractPassword {
                            id,
                            password: Password::default(),
                        }));
                        continue;
                    }
                }

                self.failed_operations
                    .insert(id, (op, (controller.progress(), status), history_error));
            }
        }
        if !failed.is_empty() {
            tasks.push(
                self.dialog_pages
                    .push_back(DialogPage::FailedOperations(failed)),
            );
            tasks.push(widget::text_input::focus(self.dialog_text_input.clone()));
        }

        Task::batch(tasks)
    }

    /// Apply the reported outputs of a batch once, even when some jobs stopped early.
    fn handle_operation_results(
        &mut self,
        completed: Vec<(u64, OperationSelection)>,
        errors: Vec<(u64, OperationError)>,
    ) -> Task<Message> {
        let mut selection = OperationSelection::default();
        let completed_any = !completed.is_empty();
        let mut tasks = vec![
            self.handle_completed_operations(completed, &mut selection),
            self.handle_operation_errors(errors, &mut selection),
            self.show_test_results(),
        ];
        if !self
            .pending_operations
            .values()
            .any(|(op, _)| op.show_progress_notification())
        {
            self.progress_operations.clear();
        }
        self.restart_folder_sizes();
        if completed_any {
            tasks.push(self.update_notification());
        }
        if completed_any || !selection.selected.is_empty() {
            tasks.push(self.rescan_operation_selection(selection));
        }
        tasks.push(self.query_all_available_space());
        Task::batch(tasks)
    }

    /// Records the verdict of the archive test `id`. The first verdict stays, so that a result
    /// arriving after the user cancelled does not replace the cancellation.
    fn finish_test(&mut self, id: u64, path: &Path, verdict: TestVerdict, reason: Option<String>) {
        self.archive_tests.entry(id).or_insert_with(|| ArchiveTest {
            path: path.to_path_buf(),
            verdict,
            reason,
        });
        self.unshown_tests.insert(id);
    }

    /// Cancels the operation `id`. A test is incomplete from now on, even if its work was already
    /// done and only the result is still on the way.
    fn cancel_operation(&mut self, id: u64) {
        let Some((operation, controller)) = self.pending_operations.get(&id) else {
            return;
        };
        controller.cancel();
        self.progress_operations.remove(&id);
        if let Operation::Verify { path, .. } = operation {
            self.archive_tests.entry(id).or_insert_with(|| ArchiveTest {
                path: path.clone(),
                verdict: TestVerdict::Incomplete,
                reason: Some(fl!("test-cancelled")),
            });
        }
    }

    /// Shows the new verdicts together, once no test is running or waiting for its password.
    fn show_test_results(&mut self) -> Task<Message> {
        let testing = |operation: &Operation| matches!(operation, Operation::Verify { .. });
        let waiting = self.pending_operations.values().any(|(op, _)| testing(op))
            || self
                .waiting_for_password
                .values()
                .any(|(op, _)| testing(op));
        if waiting || self.unshown_tests.is_empty() {
            return Task::none();
        }
        let ids = std::mem::take(&mut self.unshown_tests);
        self.dialog_pages
            .push_back(DialogPage::TestResults(ids.into_iter().collect()))
    }

    /// Handles a dialog closed without being confirmed.
    fn dialog_dismissed(&mut self, page: &DialogPage) -> Task<Message> {
        if matches!(page, DialogPage::CompareContents) {
            return self.stop_content_compare();
        }
        if let DialogPage::ExtractPassword { id, .. } = page
            && let Some((operation, progress)) = self.waiting_for_password.remove(id)
        {
            if let Operation::Verify { path, .. } = operation {
                let reason = Some(fl!("test-no-password"));
                self.finish_test(*id, &path, TestVerdict::Incomplete, reason);
                return self.show_test_results();
            }
            self.failed_operations.insert(
                *id,
                (
                    operation,
                    (progress, ControllerStatus::Cancelled),
                    String::new(),
                ),
            );
        }
        Task::none()
    }

    /// Makes every tab forget the folder sizes that changes of `paths` affect.
    fn invalidate_folder_sizes(&mut self, paths: &[PathBuf]) {
        self.for_each_tab(|tab| {
            for path in paths {
                tab.folder_sizes.get_mut().invalidate(path);
                tab.invalidate_dir_sizes(path);
            }
        });
        let _ = self.update_watcher();
    }

    /// Makes every tab count again what changed while it was being counted.
    fn restart_folder_sizes(&mut self) {
        self.for_each_tab(|tab| tab.folder_sizes.get_mut().restart_outdated());
    }

    fn for_each_tab(&mut self, mut apply: impl FnMut(&mut Tab)) {
        let entities: Box<[_]> = self.tab_model.iter().collect();
        for entity in entities {
            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                apply(tab);
            }
        }
    }

    fn remove_window(&mut self, id: &window::Id) {
        if let Some(window) = self.windows.remove(id)
            && let WindowKind::Desktop(entity) = window.kind
        {
            self.tab_model.remove(entity);
        }
    }

    fn rescan_operation_selection(&mut self, op_sel: OperationSelection) -> Task<Message> {
        log::info!("rescan_operation_selection {op_sel:?}");
        let entity = self.tab_model.active();
        let Some(tab) = self.tab_model.data::<Tab>(entity) else {
            return Task::none();
        };
        let Some(items) = tab.items_opt() else {
            return Task::none();
        };
        for item in items {
            if item.state.selected {
                if let Some(path) = item.path_opt()
                    && (op_sel.selected.contains(path) || op_sel.ignored.contains(path))
                {
                    // Ignore if path in selected or ignored paths
                    continue;
                }

                // Return if there is a previous selection not matching
                return Task::none();
            }
        }
        self.update_tab(entity, tab.location.clone(), Some(op_sel.selected))
    }

    fn update_tab(
        &mut self,
        entity: Entity,
        location: Location,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        if let Location::Search(_, term, ..) = location {
            // A stopped search keeps its partial results through finished operations and
            // file changes; searching again, Reload or navigating starts it anew
            if self
                .tab_model
                .data::<Tab>(entity)
                .is_some_and(Tab::search_stopped)
            {
                return Task::none();
            }
            self.search_set(entity, Some(term), selection_paths)
        } else {
            self.rescan_tab(entity, location, selection_paths)
        }
    }

    fn rescan_tab(
        &mut self,
        entity: Entity,
        location: Location,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        log::info!("rescan_tab {entity:?} {location:?} {selection_paths:?}");
        let icon_sizes = self.config.tab.icon_sizes;
        let mounter_items = self.mounter_items.clone();
        // Asked apart from the scan so that none waits for another
        let space = self.query_available_space(entity);
        let git = self.want_git_badges(entity);

        let scan = Task::future(async move {
            let location2 = location.clone();
            match tokio::task::spawn_blocking(move || location2.scan(icon_sizes)).await {
                Ok((parent_item_opt, mut items)) => {
                    #[cfg(feature = "gvfs")]
                    {
                        let mounter_paths: Box<[_]> = mounter_items
                            .values()
                            .flatten()
                            .filter_map(MounterItem::path)
                            .collect();
                        if !mounter_paths.is_empty() {
                            for item in &mut items {
                                item.is_mount_point =
                                    item.path_opt().is_some_and(|p| mounter_paths.contains(p));
                            }
                        }
                    }

                    cosmic::action::app(Message::TabRescan(
                        entity,
                        location,
                        parent_item_opt,
                        items,
                        selection_paths,
                    ))
                }
                Err(err) => {
                    log::warn!("failed to rescan: {err}");
                    cosmic::action::none()
                }
            }
        });
        Task::batch([space, git, scan])
    }

    /// Asks for the Git badges of a tab that is being refreshed. They are read once the
    /// current message is dealt with, together for all tabs it refreshes.
    fn want_git_badges(&mut self, entity: Entity) -> Task<Message> {
        self.git_wanted.insert(entity);
        Task::done(cosmic::action::app(Message::ReadGitBadges))
    }

    /// Reads the Git badges asked for in the background, unless they are being read: a
    /// slow repository is then read again only after that.
    fn read_git_badges(&mut self) -> Task<Message> {
        if self.git_reading {
            return Task::none();
        }
        let folders: FxHashSet<PathBuf> = std::mem::take(&mut self.git_wanted)
            .into_iter()
            .filter_map(|entity| self.tab_model.data::<Tab>(entity)?.git_folder().cloned())
            .collect();
        if folders.is_empty() {
            return Task::none();
        }
        self.git_reading = true;
        let folders = Vec::from_iter(folders);
        Task::future(async move {
            let query = folders.clone();
            let badges = tokio::task::spawn_blocking(move || read_badges(&query))
                .await
                .unwrap_or_else(|err| {
                    log::warn!("failed to read git badges: {err}");
                    GitBadges::default()
                });
            cosmic::action::app(Message::GitBadges(folders, Arc::new(badges)))
        })
    }

    /// Asks for the available space shown in the status bar of a tab.
    fn query_available_space(&self, entity: Entity) -> Task<Message> {
        let Some(path) = self
            .tab_model
            .data::<Tab>(entity)
            .filter(|tab| matches!(tab.mode, tab::Mode::App))
            .and_then(|tab| tab.location.path_opt().cloned())
        else {
            return Task::none();
        };
        Task::future(async move {
            let query = path.clone();
            match tokio::task::spawn_blocking(move || tab::available_space(&query)).await {
                Ok(space) => cosmic::action::app(Message::AvailableSpace(entity, path, space)),
                Err(err) => {
                    log::warn!("failed to get available space: {err}");
                    cosmic::action::none()
                }
            }
        })
    }

    /// An operation may change the space of any filesystem that a tab shows.
    fn query_all_available_space(&self) -> Task<Message> {
        Task::batch(
            self.tab_model
                .iter()
                .map(|entity| self.query_available_space(entity)),
        )
    }

    fn refresh_trash_state(&mut self) -> Task<Message> {
        self.trash_state_request += 1;
        let request = self.trash_state_request;
        Task::perform(
            async {
                tokio::task::spawn_blocking(Trash::try_entries)
                    .await
                    .map_err(crate::err_str)?
                    .map(|entries| entries == 0)
            },
            move |result| cosmic::action::app(Message::TrashStateLoaded { request, result }),
        )
    }

    fn trash_subscription(key: MounterKey, changes: watch::Receiver<()>) -> Subscription<Message> {
        struct TrashChanges {
            key: MounterKey,
            changes: watch::Receiver<()>,
        }
        impl std::hash::Hash for TrashChanges {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.key.hash(state);
            }
        }

        Subscription::run_with(TrashChanges { key, changes }, |source| {
            futures::stream::unfold(source.changes.clone(), |mut changes| async move {
                changes.changed().await.ok()?;
                Some((Message::RescanTrash, changes))
            })
        })
    }

    fn rescan_trash(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                tab.location
                    .is_trash()
                    .then_some((entity, tab.location.clone()))
            })
            .collect();

        let commands = needs_reload
            .into_iter()
            .map(|(entity, location)| self.update_tab(entity, location, None));

        Task::batch(commands)
    }

    fn rescan_recents(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = self
            .tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                tab.location
                    .is_recents()
                    .then_some((entity, tab.location.clone()))
            })
            .collect();

        let commands = needs_reload
            .into_iter()
            .map(|(entity, location)| self.update_tab(entity, location, None));

        Task::batch(commands)
    }

    fn search_get(&self) -> Option<&str> {
        let entity = self.tab_model.active();
        let tab = self.tab_model.data::<Tab>(entity)?;
        match &tab.location {
            Location::Search(_, term, ..) => Some(term),
            _ => None,
        }
    }

    fn search_set_active(&mut self, term_opt: Option<String>) -> Task<Message> {
        let entity = self.tab_model.active();
        self.search_set(entity, term_opt, None)
    }

    fn search_set(
        &mut self,
        tab: Entity,
        term_opt: Option<String>,
        selection_paths: Option<Vec<PathBuf>>,
    ) -> Task<Message> {
        let mut title_location_opt = None;
        let mut refined = false;
        if let Some(tab) = self.tab_model.data_mut::<Tab>(tab) {
            let location_opt = match term_opt {
                Some(term) => {
                    let search_location = if let Some(path) = tab.location.path_opt() {
                        Some(SearchLocation::Path(path.clone()))
                    } else if tab.location.is_recents() {
                        Some(SearchLocation::Recents)
                    } else if tab.location.is_trash() {
                        Some(SearchLocation::Trash)
                    } else {
                        None
                    };

                    search_location.map(|search_location| {
                        (
                            Location::Search(
                                search_location,
                                term,
                                tab.config.show_hidden,
                                Instant::now(),
                            ),
                            true,
                        )
                    })
                }
                None => match &tab.location {
                    Location::Search(search_location, ..) => match search_location {
                        SearchLocation::Path(path) => Some((Location::Path(path.clone()), false)),
                        SearchLocation::Recents => Some((Location::Recents, false)),
                        SearchLocation::Trash => Some((Location::Trash, false)),
                    },
                    _ => None,
                },
            };
            if let Some((location, focus_search)) = location_opt {
                refined = tab.location.is_refined_by(&location);
                tab.change_location(&location, None);
                title_location_opt = Some((tab.title(), tab.location.clone(), focus_search));
            }
        }
        if let Some((title, location, focus_search)) = title_location_opt {
            self.tab_model.text_set(tab, title);
            if refined {
                // The folder is known since the search was opened
                return Task::batch([
                    self.update_title(),
                    widget::text_input::focus(self.search_id.clone()),
                ]);
            }
            return Task::batch([
                self.update_title(),
                self.update_watcher(),
                self.rescan_tab(tab, location, selection_paths),
                if focus_search {
                    widget::text_input::focus(self.search_id.clone())
                } else {
                    Task::none()
                },
            ]);
        }
        Task::none()
    }

    fn selected_paths(
        &self,
        entity_opt: Option<Entity>,
    ) -> impl Iterator<Item = PathBuf> + use<'_> {
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        self.tab_model
            .data::<Tab>(entity)
            .into_iter()
            .flat_map(|tab| {
                tab.selected_locations()
                    .into_iter()
                    .filter_map(Location::into_path_opt)
            })
    }

    fn set_cut(&mut self, entity_opt: Option<Entity>) {
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
            tab.cut_selected();
        }
    }

    fn update_config(&mut self) -> Task<Message> {
        crate::scan::set_index_memory(self.config.search_memory_mb);
        crate::scan::set_use_desktop_index(self.config.use_desktop_index);
        crate::tab::set_search_contents(self.config.search_contents);
        self.update_nav_model();
        // Tabs are collected first to placate the borrowck
        let tabs: Box<[_]> = self.tab_model.iter().collect();
        let commands = std::iter::once(cosmic::command::set_theme(self.config.app_theme.theme()))
            .chain(tabs.into_iter().map(|entity| {
                self.update(Message::TabMessage(
                    Some(entity),
                    tab::Message::Config(self.config.tab),
                ))
            }));
        Task::batch(commands)
    }

    fn update_desktop(&mut self) -> Task<Message> {
        let needs_reload: Box<[_]> = (self.tab_model.iter())
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                if let Location::Desktop(path, output, _) = &tab.location {
                    Some((
                        entity,
                        Location::Desktop(path.clone(), output.clone(), self.config.desktop),
                    ))
                } else {
                    None
                }
            })
            .collect();

        let mut commands = Vec::with_capacity(needs_reload.len());
        for (entity, location) in needs_reload {
            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                tab.location = location.clone();
            }
            commands.push(self.update_tab(entity, location, None));
        }
        Task::batch(commands)
    }

    fn activate_nav_model_location(&mut self, location: &Location) {
        let nav_bar_id = self.nav_model.iter().find(|&id| {
            self.nav_model
                .data::<Location>(id)
                .is_some_and(|l| l == location)
                || self
                    .nav_model
                    .data::<SavedSearchIndex>(id)
                    .and_then(|SavedSearchIndex(i)| self.config.saved_searches.get(*i))
                    .is_some_and(|search| search.matches(location))
        });

        if let Some(id) = nav_bar_id {
            self.nav_model.activate(id);
        } else {
            let active = self.nav_model.active();
            segmented_button::Selectable::deactivate(&mut self.nav_model, active);
        }
    }

    fn with_mounter_item(
        mut b: segmented_button::BuilderEntity<segmented_button::SingleSelect>,
        key: MounterKey,
        item: &MounterItem,
    ) -> segmented_button::BuilderEntity<segmented_button::SingleSelect> {
        b = b.data(MounterData(key, item.clone()));
        if let Some(icon) = item.icon(true) {
            b = b.icon(icon::icon(icon).size(16));
        }
        if item.is_mounted() {
            b = b.closable();
        }
        b
    }

    fn take_remote_item<'a>(
        items: &mut Vec<(MounterKey, &'a MounterItem)>,
        path: &Path,
    ) -> Option<(MounterKey, &'a MounterItem)> {
        items
            .iter()
            .position(|(_, item)| item.is_remote() && item.path().as_deref() == Some(path))
            .map(|i| items.remove(i))
    }

    fn sorted_mounter_items(&self) -> Vec<(MounterKey, &MounterItem)> {
        let mut items: Vec<_> = self
            .mounter_items
            .iter()
            .flat_map(|(key, items)| items.iter().map(move |item| (*key, item)))
            .collect();
        items.sort_by(|a, b| LANGUAGE_SORTER.compare(&a.1.name(), &b.1.name()));
        items
    }

    fn trash_icon_name(&self) -> &'static str {
        if self.trash_is_empty {
            "user-trash-symbolic"
        } else {
            "user-trash-full-symbolic"
        }
    }

    /// Names the path bars and tabs after the current mounts and bookmarks.
    fn update_places(&mut self) {
        self.places = Arc::new(Places::new(
            &self.config.favorites,
            self.mounter_items.values().flatten(),
        ));
        let entities: Box<[_]> = self.tab_model.iter().collect();
        for entity in entities {
            let title_opt = self
                .tab_model
                .data_mut::<Tab>(entity)
                .and_then(|tab| tab.set_places(&self.places).then(|| tab.title()));
            if let Some(title) = title_opt {
                self.tab_model.text_set(entity, title);
            }
        }
    }

    fn update_nav_model(&mut self) {
        let mut nav_model = segmented_button::ModelBuilder::default();

        if self.config.show_recents {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("recents"))
                    .icon(icon::from_name("document-open-recent-symbolic"))
                    .data(Location::Recents)
            });
        }

        let mut nav_items = self.sorted_mounter_items();

        for (favorite_i, favorite) in self.config.favorites.iter().enumerate() {
            if let Some(path) = favorite.path_opt() {
                let mounter_item = if matches!(favorite, Favorite::Network { .. }) {
                    Self::take_remote_item(&mut nav_items, &path)
                } else {
                    None
                };
                let name = favorite.display_name().unwrap_or_else(|| fl!("filesystem"));
                nav_model = nav_model.insert(move |b| {
                    let mut b = b
                        .text(name.clone())
                        .icon(
                            icon::icon(if path.is_dir() {
                                folder_icon_symbolic(&path, 16)
                            } else {
                                icon::from_name("text-x-generic-symbolic").size(16).handle()
                            })
                            .size(16),
                        )
                        .data(match favorite {
                            Favorite::Network { uri, name, path } => {
                                Location::Network(uri.clone(), name.clone(), Some(path.to_owned()))
                            }
                            _ => Location::Path(path.clone()),
                        })
                        .data(FavoriteIndex(favorite_i));
                    if let Some((key, item)) = mounter_item {
                        b = Self::with_mounter_item(b, key, item);
                    }
                    b
                });
            }
        }

        for (search_i, search) in self.config.saved_searches.iter().enumerate() {
            nav_model = nav_model.insert(|b| {
                let b = b
                    .text(search.name.clone())
                    .icon(icon::from_name("folder-saved-search-symbolic").size(16))
                    .data(SavedSearchIndex(search_i));
                if search_i == 0 { b.divider_above() } else { b }
            });
        }

        nav_model = nav_model.insert(|b| {
            b.text(fl!("trash"))
                .icon(icon::from_name(self.trash_icon_name()).size(16))
                .data(Location::Trash)
                .divider_above()
        });

        if !MOUNTERS.is_empty() {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("networks"))
                    .icon(icon::icon(
                        icon::from_name("network-workgroup-symbolic")
                            .size(16)
                            .handle(),
                    ))
                    .data(Location::Network(
                        "network:///".to_string(),
                        fl!("networks"),
                        None,
                    ))
                    .divider_above()
            });
        }

        // Add items to nav model
        for (i, (key, item)) in nav_items.into_iter().enumerate() {
            nav_model = nav_model.insert(|mut b| {
                b = Self::with_mounter_item(b.text(item.name()), key, item);
                let uri = item.uri();
                if let Some(path) = item.path() {
                    if item.is_remote() {
                        b = b.data(Location::Network(uri, item.name(), Some(path)));
                    } else {
                        b = b.data(Location::Path(path));
                    }
                } else if !uri.is_empty() {
                    b = b.data(Location::Network(uri, item.name(), None));
                }
                if i == 0 {
                    b = b.divider_above();
                }
                b
            });
        }

        self.nav_model = nav_model.build();
        self.update_places();

        let tab_entity = self.tab_model.active();
        if let Some(tab) = self.tab_model.data::<Tab>(tab_entity) {
            self.activate_nav_model_location(&tab.location.clone());
        }
    }

    fn update_notification(&mut self) -> Task<Message> {
        // Handle closing notification if there are no operations
        if self.pending_operations.is_empty() {
            #[cfg(feature = "notify")]
            if let Some(notification_arc) = self.notification_opt.take() {
                return Task::future(async move {
                    tokio::task::spawn_blocking(move || {
                        //TODO: this is nasty
                        let notification_mutex = Arc::try_unwrap(notification_arc).unwrap();
                        let notification = notification_mutex.into_inner().unwrap();
                        notification.close();
                    })
                    .await
                    .unwrap();
                    cosmic::action::app(Message::MaybeExit)
                });
            }
        }

        Task::none()
    }

    fn update_title(&mut self) -> Task<Message> {
        let window_title = match self.tab_model.text(self.tab_model.active()) {
            Some(tab_title) => format!("{tab_title} — {}", fl!("app-name")),
            None => fl!("app-name"),
        };
        if let Some(window_id) = self.core.main_window_id() {
            self.set_window_title(window_title, window_id)
        } else {
            Task::none()
        }
    }

    fn update_watcher(&mut self) -> Task<Message> {
        if let Some((mut watcher, old_paths)) = self.watcher_opt.take() {
            let new_paths: FxHashSet<_> = self
                .tab_model
                .iter()
                .filter_map(|entity| self.tab_model.data::<Tab>(entity))
                .flat_map(|tab| {
                    tab.location
                        .path_opt()
                        .into_iter()
                        .chain(tab.dir_size_watch_paths())
                        .cloned()
                })
                .collect();

            // Unwatch paths no longer used
            for path in &old_paths {
                if !new_paths.contains(path) {
                    match watcher.unwatch(path) {
                        Ok(()) => {
                            log::debug!("unwatching {}", path.display());
                        }
                        Err(err) => {
                            log::debug!("failed to unwatch {}: {}", path.display(), err);
                        }
                    }
                }
            }

            // Watch new paths
            for path in &new_paths {
                if !old_paths.contains(path) {
                    match watcher.watch(path, notify::RecursiveMode::NonRecursive) {
                        Ok(()) => {
                            log::debug!("watching {}", path.display());
                        }
                        Err(err) => {
                            log::debug!("failed to watch {}: {}", path.display(), err);
                        }
                    }
                }
            }

            self.watcher_opt = Some((watcher, new_paths));
        }

        //TODO: should any of this run in a command?
        Task::none()
    }

    fn network_drive(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxs, space_m, ..
        } = theme::spacing();
        let mut table = widget::column::with_capacity(8);
        for (i, line) in fl!("network-drive-schemes").lines().enumerate() {
            let mut row = widget::row::with_capacity(2);
            for part in line.split(',') {
                row = row.push(
                    widget::container(if i == 0 {
                        widget::text::heading(part.to_string())
                    } else {
                        widget::text::body(part.to_string())
                    })
                    .width(Length::Fill)
                    .padding(space_xxs),
                );
            }
            table = table.push(row);
            if i == 0 {
                table = table.push(widget::divider::horizontal::light());
            }
        }
        widget::column::with_children([
            widget::text::body(fl!("network-drive-description")).into(),
            table.into(),
        ])
        .spacing(space_m)
        .into()
    }

    fn desktop_view_options(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_m, space_l, ..
        } = theme::spacing();
        let config = self.config.desktop;

        let show_on_desktop = settings::section()
            .title(fl!("show-on-desktop"))
            .add(
                settings::item::builder(fl!("desktop-folder-content")).toggler(
                    config.show_content,
                    move |show_content| {
                        Message::DesktopConfig(DesktopConfig {
                            show_content,
                            ..config
                        })
                    },
                ),
            )
            .add(settings::item::builder(fl!("mounted-drives")).toggler(
                config.show_mounted_drives,
                move |show_mounted_drives| {
                    Message::DesktopConfig(DesktopConfig {
                        show_mounted_drives,
                        ..config
                    })
                },
            ))
            .add(settings::item::builder(fl!("trash-folder-icon")).toggler(
                config.show_trash,
                move |show_trash| {
                    Message::DesktopConfig(DesktopConfig {
                        show_trash,
                        ..config
                    })
                },
            ));

        let icon_size = config.icon_size;
        let grid_spacing = config.grid_spacing;
        let icon_size_and_spacing = settings::section()
            .title(fl!("icon-size-and-spacing"))
            .add(
                settings::item::builder(fl!("icon-size"))
                    .description(format!("{icon_size}%"))
                    .control(
                        widget::slider(50..=500, icon_size.get(), move |new_value| {
                            Message::DesktopConfig(DesktopConfig {
                                icon_size: NonZeroU16::new(new_value).unwrap_or(icon_size),
                                ..config
                            })
                        })
                        .step(25u16),
                    ),
            )
            .add(
                settings::item::builder(fl!("grid-spacing"))
                    .description(format!("{grid_spacing}%"))
                    .control(
                        widget::slider(50..=500, grid_spacing.get(), move |new_value| {
                            Message::DesktopConfig(DesktopConfig {
                                grid_spacing: NonZeroU16::new(new_value).unwrap_or(grid_spacing),
                                ..config
                            })
                        })
                        .step(25u16),
                    ),
            );

        widget::column::with_capacity(2)
            .padding([0, space_l, space_l, space_l])
            .spacing(space_m)
            .push(show_on_desktop)
            .push(icon_size_and_spacing)
            .into()
    }

    /// The running content searches of all tabs, in tab order.
    fn search_activities(&self) -> Vec<(Entity, tab::SearchActivity)> {
        self.tab_model
            .iter()
            .filter_map(|entity| {
                let tab = self.tab_model.data::<Tab>(entity)?;
                Some((entity, tab.search_activity()?))
            })
            .collect()
    }

    fn edit_history(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing { space_m, .. } = theme::spacing();

        let mut children = Vec::new();

        let searches = self.search_activities();
        if !searches.is_empty() {
            let mut section = widget::settings::section().title(fl!("searches"));
            for (entity, search) in &searches {
                section = section.add(search_row(*entity, search));
            }
            children.push(section.into());
        }

        if !self.pending_operations.is_empty()
            || self
                .waiting_for_password
                .values()
                .any(|(op, _)| matches!(op, Operation::Extract { .. }))
        {
            let mut section = widget::settings::section().title(fl!("pending"));
            for (id, (op, controller)) in self.pending_operations.iter().rev() {
                section = section.add(pending_row(
                    *id,
                    op,
                    controller,
                    self.progress_trackers
                        .get(id)
                        .map_or(&Rates::default(), ProgressTracker::rates),
                ));
            }
            for (op, progress) in self.waiting_for_password.values().rev() {
                if matches!(op, Operation::Extract { .. }) {
                    section = section.add(widget::column::with_children([
                        widget::text::body(op.pending_text(*progress, ControllerStatus::Running))
                            .into(),
                        widget::text::body(fl!("extract-password-required")).into(),
                    ]));
                }
            }
            children.push(section.into());
        }

        // Archive tests are listed by verdict instead of as failed or complete operations
        let is_test = |op: &Operation| matches!(op, Operation::Verify { .. });

        if !self.archive_tests.is_empty() {
            let mut section = widget::settings::section().title(fl!("test-history"));
            for test in self.archive_tests.values().rev() {
                section = section.add(widget::text::body(test.text()));
            }
            children.push(section.into());
        }

        for (status, title) in [
            (ControllerStatus::Failed, fl!("failed")),
            (ControllerStatus::Cancelled, fl!("cancelled")),
        ] {
            let mut rows = self
                .failed_operations
                .values()
                .rev()
                .filter(|(op, (_, outcome), _)| !is_test(op) && *outcome == status)
                .peekable();
            if rows.peek().is_none() {
                continue;
            }
            let mut section = widget::settings::section().title(title);
            for (op, (progress, _), error) in rows {
                if status == ControllerStatus::Cancelled {
                    let mut row =
                        widget::column::with_children([
                            widget::text::body(op.cancelled_text()).into()
                        ]);
                    if !error.is_empty() {
                        row = row.push(widget::text::body(error));
                    }
                    section = section.add(row);
                } else {
                    section = section.add(widget::column::with_children([
                        widget::text::body(op.pending_text(*progress, status)).into(),
                        widget::text::body(error).into(),
                    ]));
                }
            }
            children.push(section.into());
        }

        if self.complete_operations.values().any(|op| !is_test(op)) {
            let mut section = widget::settings::section().title(fl!("complete"));
            for op in self
                .complete_operations
                .values()
                .rev()
                .filter(|op| !is_test(op))
            {
                section = section.add(widget::text::body(op.completed_text()));
            }
            children.push(section.into());
        }

        if children.is_empty() {
            children.push(widget::text::body(fl!("no-history")).into());
        }

        widget::column::with_children(children)
            .spacing(space_m)
            .into()
    }

    fn preview<'a>(
        &'a self,
        entity_opt: &Option<Entity>,
        kind: &'a PreviewKind,
        context_drawer: bool,
    ) -> Element<'a, tab::Message> {
        let cosmic_theme::Spacing { space_l, .. } = theme::spacing();

        let mut children = Vec::with_capacity(1);
        let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
        let military_time = self.config.tab.military_time;
        match kind {
            PreviewKind::Custom(PreviewItem(item)) => {
                let dir_size = self
                    .tab_model
                    .data::<Tab>(entity)
                    .and_then(|tab| tab.dir_size(item));
                children.push(item.preview_view(
                    Some(&self.mime_app_cache),
                    military_time,
                    dir_size,
                ));
            }
            PreviewKind::Location(location) => {
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if item.location_opt.as_ref() == Some(location) {
                            children.push(item.preview_view(
                                Some(&self.mime_app_cache),
                                military_time,
                                tab.dir_size(item),
                            ));
                            // Only show one property view to avoid issues like hangs when generating
                            // preview images on thousands of files
                            break;
                        }
                    }
                }
            }
            PreviewKind::Selected => {
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    let preview_opt = {
                        let mut selected = items.iter().filter(|item| item.state.selected);

                        match (selected.next(), selected.next()) {
                            // At least two selected items
                            (Some(_), Some(_)) => {
                                Some(tab.multi_preview_view(Some(&self.mime_app_cache)))
                            }
                            // Exactly one selected item
                            (Some(item), None) => Some(item.preview_view(
                                Some(&self.mime_app_cache),
                                military_time,
                                tab.dir_size(item),
                            )),
                            // No selected items
                            _ => None,
                        }
                    };

                    if let Some(preview) = preview_opt {
                        children.push(preview);
                    }

                    if children.is_empty()
                        && let Some(item) = &tab.parent_item_opt
                    {
                        children.push(item.preview_view(
                            Some(&self.mime_app_cache),
                            military_time,
                            tab.dir_size(item),
                        ));
                    }
                }
            }
        }
        widget::column::with_children(children)
            .padding(if context_drawer {
                [0, 0, 0, 0]
            } else {
                [0, space_l, space_l, space_l]
            })
            .into()
    }

    fn settings(&self) -> Element<'_, Message> {
        let tab_config = self.config.tab;

        settings::view_column(vec![
            settings::section()
                .title(fl!("appearance"))
                .add({
                    let app_theme_selected = match self.config.app_theme {
                        AppTheme::Dark => 1,
                        AppTheme::Light => 2,
                        AppTheme::System => 0,
                    };
                    settings::item::builder(fl!("theme")).control(widget::dropdown(
                        &self.app_themes,
                        Some(app_theme_selected),
                        move |index| {
                            Message::AppTheme(match index {
                                1 => AppTheme::Dark,
                                2 => AppTheme::Light,
                                _ => AppTheme::System,
                            })
                        },
                    ))
                })
                .into(),
            settings::section()
                .title(fl!("type-to-search"))
                .add(
                    settings::item::builder(fl!("type-to-search-recursive")).radio(
                        TypeToSearch::Recursive,
                        Some(self.config.type_to_search),
                        Message::SetTypeToSearch,
                    ),
                )
                .add(
                    settings::item::builder(fl!("type-to-search-enter-path")).radio(
                        TypeToSearch::EnterPath,
                        Some(self.config.type_to_search),
                        Message::SetTypeToSearch,
                    ),
                )
                .add(settings::item::builder(fl!("type-to-search-select")).radio(
                    TypeToSearch::SelectByPrefix,
                    Some(self.config.type_to_search),
                    Message::SetTypeToSearch,
                ))
                .into(),
            settings::section()
                .title(fl!("other"))
                .add({
                    settings::item::builder(fl!("single-click")).toggler(
                        tab_config.single_click,
                        move |single_click| {
                            Message::TabConfig(TabConfig {
                                single_click,
                                ..tab_config
                            })
                        },
                    )
                })
                .add({
                    settings::item::builder(fl!("group-by-default")).control(widget::dropdown(
                        GroupBy::ALL.map(|group_by| group_by.label(false)).to_vec(),
                        GroupBy::ALL
                            .iter()
                            .position(|&group_by| group_by == tab_config.group_by),
                        move |index| {
                            Message::TabConfig(TabConfig {
                                group_by: GroupBy::ALL[index],
                                ..tab_config
                            })
                        },
                    ))
                })
                .add({
                    settings::item::builder(fl!("show-recents"))
                        .toggler(self.config.show_recents, Message::SetShowRecents)
                })
                .add({
                    settings::item::builder(fl!("verify-copies"))
                        .description(fl!("verify-copies-description"))
                        .toggler(self.config.verify_copies, Message::SetVerifyCopies)
                })
                .add({
                    settings::item::builder(fl!("search-contents"))
                        .description(fl!("search-contents-description"))
                        .toggler(self.config.search_contents, Message::SetSearchContents)
                })
                .add({
                    settings::item::builder(fl!("use-desktop-index"))
                        .description(fl!("use-desktop-index-description"))
                        .toggler(self.config.use_desktop_index, Message::SetUseDesktopIndex)
                })
                .add({
                    settings::item::builder(fl!("search-memory"))
                        .description(fl!("search-memory-description"))
                        .control(widget::dropdown(
                            SEARCH_MEMORY_MB.map(search_memory_label).to_vec(),
                            SEARCH_MEMORY_MB
                                .iter()
                                .position(|&megabytes| megabytes == self.config.search_memory_mb),
                            |index| Message::SetSearchMemory(SEARCH_MEMORY_MB[index]),
                        ))
                })
                .into(),
        ])
        .into()
    }

    /// What a sidebar entry shows in a tab; a drive that is not mounted has nothing to show.
    fn nav_location(&self, entity: Entity) -> Option<Location> {
        if let Some(search) = self.nav_saved_search(entity) {
            return Some(search.location(self.config.tab.show_hidden));
        }
        self.nav_model.data::<Location>(entity).cloned()
    }

    /// The saved search shown by the sidebar row `entity`.
    fn nav_saved_search(&self, entity: Entity) -> Option<SavedSearch> {
        let SavedSearchIndex(i) = self.nav_model.data::<SavedSearchIndex>(entity)?;
        self.config.saved_searches.get(*i).cloned()
    }

    /// Shows a dialog that asks for a name, with the name selected for typing over.
    fn push_name_dialog(&mut self, page: DialogPage) -> Task<Message> {
        Task::batch([
            self.dialog_pages.push_back(page),
            widget::text_input::focus(self.dialog_text_input.clone()),
            widget::text_input::select_all(self.dialog_text_input.clone()),
        ])
    }

    /// Keeps `search` in the sidebar, or renames the kept search `replace` to its name. Saving
    /// a search that is already kept renames it instead of adding it a second time.
    fn save_search(&mut self, search: SavedSearch, replace: Option<SavedSearch>) -> bool {
        let mut saved_searches = self.config.saved_searches.clone();
        let old = replace.as_ref().unwrap_or(&search);
        let existing = saved_searches
            .iter_mut()
            .find(|saved| saved.scope == old.scope && saved.query == old.query);
        match existing {
            Some(saved) => *saved = search,
            None if replace.is_some() => return false,
            None => saved_searches.push(search),
        }
        let Some(config_handler) = &self.config_handler else {
            log::warn!("failed to save searches: no config handler");
            self.config.saved_searches = saved_searches;
            return true;
        };
        match self
            .config
            .set_saved_searches(config_handler, saved_searches)
        {
            Ok(_) => true,
            Err(err) => {
                log::warn!("failed to save searches: {err}");
                false
            }
        }
    }

    /// Favorite rows of the sidebar, top to bottom, with their index in the favorites.
    fn nav_favorites(&self) -> Vec<(Entity, usize)> {
        self.nav_model
            .iter()
            .filter_map(|entity| {
                let FavoriteIndex(i) = self.nav_model.data::<FavoriteIndex>(entity)?;
                Some((entity, *i))
            })
            .collect()
    }

    /// Saves a new list of favorites. Returns false if it could not be saved.
    fn save_favorites(&mut self, favorites: Vec<Favorite>) -> bool {
        let Some(config_handler) = &self.config_handler else {
            log::warn!("failed to save favorites: no config handler");
            self.config.favorites = favorites;
            return true;
        };
        match self.config.set_favorites(config_handler, favorites) {
            Ok(_) => true,
            Err(err) => {
                log::warn!("failed to save favorites: {err}");
                false
            }
        }
    }

    /// Reorders a favorite, for dragging, the context menu and the keyboard alike.
    fn move_nav_favorite(&mut self, entity: Entity, change: FavoriteMove) {
        let mut rows = self.nav_favorites();
        let Some(row) = rows.iter().position(|&(e, _)| e == entity) else {
            return;
        };
        let shown: Vec<usize> = rows.iter().map(|&(_, i)| i).collect();
        let Some((favorites, from, to)) =
            sidebar::move_favorite(&self.config.favorites, &shown, row, change)
        else {
            return;
        };
        let first = self.nav_model.position(rows[0].0);
        if !self.save_favorites(favorites) {
            self.update_nav_model();
            return;
        }
        // Move the items instead of rebuilding the sidebar, so that the selection, the
        // keyboard focus and any mounted share stay with the favorite they belong to
        let Some(first) = first else {
            return;
        };
        for (_, i) in &mut rows {
            *i = sidebar::index_after_move(*i, from, to);
        }
        rows.sort_unstable_by_key(|&(_, i)| i);
        for (position, (entity, i)) in (first..).zip(rows) {
            self.nav_model.position_set(entity, position);
            self.nav_model.data_set(entity, FavoriteIndex(i));
        }
    }

    /// Adds folders to the favorites before the given favorite row. Folders which already
    /// are favorites stay where they are.
    fn insert_favorites(&mut self, row_slot: usize, paths: &[PathBuf]) -> Task<Message> {
        let shown: Vec<usize> = self.nav_favorites().iter().map(|&(_, i)| i).collect();
        let mut favorites = self.config.favorites.clone();
        let mut index = sidebar::insert_index(&shown, row_slot)
            .unwrap_or(favorites.len())
            .min(favorites.len());
        for path in paths {
            let favorite = Favorite::from_path(path.clone());
            let favorite_path = favorite.path_opt();
            if !favorites.iter().any(|f| f.path_opt() == favorite_path) {
                favorites.insert(index, favorite);
                index += 1;
            }
        }
        if favorites == self.config.favorites || !self.save_favorites(favorites) {
            return Task::none();
        }
        self.update_config()
    }

    // Update favorites based on renaming or moving dirs.
    fn update_favorites(&mut self, path_changes: &[(impl AsRef<Path>, impl AsRef<Path>)]) -> bool {
        let mut favorites_changed = false;
        let favorites = self
            .config
            .favorites
            .iter()
            .map(|favorite| {
                match favorite {
                    Favorite::Path(path) => {
                        for (from, to) in path_changes.iter().map(|(f, t)| (f.as_ref(), t.as_ref()))
                        {
                            if path.starts_with(from)
                                && let Ok(relative) = path.strip_prefix(from)
                            {
                                favorites_changed = true;
                                return Favorite::from_path(to.join(relative));
                            }
                        }
                    }
                    Favorite::Named { path, name } => {
                        for (from, to) in path_changes.iter().map(|(f, t)| (f.as_ref(), t.as_ref()))
                        {
                            if path.starts_with(from)
                                && let Ok(relative) = path.strip_prefix(from)
                            {
                                favorites_changed = true;
                                return Favorite::Named {
                                    path: to.join(relative),
                                    name: name.clone(),
                                };
                            }
                        }
                    }
                    _ => {}
                }
                favorite.clone()
            })
            .collect();

        if favorites_changed {
            if let Some(config_handler) = &self.config_handler {
                match self.config.set_favorites(config_handler, favorites) {
                    Ok(updated) => {
                        if updated {
                            return true;
                        }
                    }
                    Err(err) => {
                        log::warn!("failed to update favorites after moving directories: {err:?}",);
                    }
                }
            } else {
                self.config.favorites = favorites;
                log::warn!(
                    "failed to update favorites after moving directories: no config handler",
                );
            }
        }

        false
    }
}

/// Implement [`Application`] to integrate with COSMIC.
/// How the Open With dialog was closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenWithClose {
    Cancel,
    Open,
}

/// Applies the closing of an Open With `page`. Cancelling changes nothing. Opening launches the
/// selected application with `spawn` and, only if that worked and the checkbox was on, makes it
/// the default for the file type. Returns the file, the application and the launch result, or
/// `None` when nothing was launched.
fn close_open_with(
    cache: &mut MimeAppCache,
    page: DialogPage,
    close: OpenWithClose,
    spawn: impl FnOnce(&mut std::process::Command) -> std::io::Result<()>,
) -> Option<(PathBuf, Arc<MimeApp>, std::io::Result<()>)> {
    let DialogPage::OpenWith {
        path,
        mime,
        selected,
        search_app_name,
        always,
        ..
    } = page
    else {
        return None;
    };
    if close == OpenWithClose::Cancel {
        return None;
    }

    let app = {
        let mut available_apps = cache.get_apps_for_mime(&mime, true);
        available_apps.retain(|(app, _)| {
            app.name
                .to_lowercase()
                .trim()
                .contains(search_app_name.to_lowercase().as_str().trim())
        });
        available_apps
            .get(selected)
            .map(|(app, _)| Arc::clone(app))?
    };
    let result = cache.open_with(&app, &mime, &path, always, spawn);
    Some((path, app, result))
}

/// The "Open with" dialog: a searchable list of applications and, below it, a checkbox to make
/// the chosen application the default for the file type.
#[allow(clippy::too_many_arguments)]
fn open_with_dialog<'a>(
    path: &'a Path,
    mime: &'a mime_guess::Mime,
    selected: usize,
    store_opt: &'a Option<Arc<MimeApp>>,
    search_app_name: &'a str,
    always: bool,
    available_apps: &[(&Arc<MimeApp>, MimeAppMatch)],
    max_size: f32,
    text_input_id: &widget::Id,
) -> widget::Dialog<'a, Message> {
    let cosmic_theme::Spacing {
        space_xxs, space_s, ..
    } = theme::spacing();
    let name = match path.file_name() {
        Some(file_name) => file_name.to_str(),
        None => path.as_os_str().to_str(),
    };

    let mut column = widget::list_column();
    let item_height = 32.0;
    let mut displayed_default = false;
    let mut last_kind = MimeAppMatch::Exact;
    for (i, &(app, kind)) in available_apps.iter().enumerate() {
        if kind != last_kind {
            match kind {
                MimeAppMatch::Related => {
                    column = column.add(widget::text::heading(fl!("related-apps")));
                }
                MimeAppMatch::Other => {
                    column = column.add(widget::text::heading(fl!("other-apps")));
                }
                _ => {}
            }
            last_kind = kind;
        }
        column = column.add(
            widget::mouse_area(
                widget::button::custom(
                    widget::row::with_children([
                        icon(app.icon()).size(32).into(),
                        if app.is_default(mime) && !displayed_default {
                            displayed_default = true;
                            widget::text::body(fl!("default-app", name = Some(app.name.as_str())))
                                .into()
                        } else {
                            widget::text::body(app.name.clone()).into()
                        },
                        widget::space::horizontal().into(),
                        if selected == i {
                            icon::from_name("checkbox-checked-symbolic").size(16).into()
                        } else {
                            widget::space::horizontal()
                                .width(Length::Fixed(16.0))
                                .into()
                        },
                    ])
                    .spacing(space_s)
                    .height(Length::Fixed(item_height))
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .class(theme::Button::MenuItem)
                .force_enabled(true),
            )
            .on_press(Message::OpenWithSelection(i))
            .on_double_press(Message::DialogComplete),
        );
    }

    // The button makes the checkbox reachable with Tab and toggled with Enter; the checkbox
    // inside handles clicks.
    let always_label = fl!(
        "open-with-always",
        filetype = crate::mime_app::mime_description(mime)
    );
    let always_toggle = widget::button::custom(
        widget::checkbox(always)
            .label(always_label)
            .on_toggle(Message::OpenWithAlways),
    )
    .id(OPEN_WITH_ALWAYS_BUTTON_ID.clone())
    .class(theme::Button::Text)
    .on_press(Message::OpenWithAlways(!always));

    let mut dialog = widget::dialog()
        .title(fl!("open-with-title", name = name))
        .primary_action(
            widget::button::suggested(fl!("open"))
                .on_press(Message::DialogComplete)
                .id(CONFIRM_OPEN_WITH_BUTTON_ID.clone()),
        )
        .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel))
        .control(
            widget::text_input::search_input(fl!("search-application"), search_app_name)
                .id(text_input_id.clone())
                .on_clear(Message::OpenWithSearchClear)
                .on_input(move |search_app_name| {
                    Message::DialogUpdate(DialogPage::OpenWith {
                        path: path.to_path_buf(),
                        mime: mime.clone(),
                        selected,
                        store_opt: store_opt.clone(),
                        search_app_name,
                        always,
                    })
                })
                .on_submit(|_| Message::DialogComplete),
        )
        .control(widget::scrollable(column).height({
            // (32 (item_height) + 5.0 (custom button padding)) + (space_xxs (list item spacing) * 2)
            let scrollable_height =
                available_apps.len() as f32 * f32::from(space_xxs).mul_add(2.0, item_height + 5.0);

            if scrollable_height > max_size {
                Length::Fixed(max_size)
            } else {
                Length::Shrink
            }
        }))
        .control(always_toggle);

    if let Some(app) = store_opt {
        dialog = dialog.tertiary_action(
            widget::button::text(fl!("browse-store", store = app.name.as_str()))
                .on_press(Message::OpenWithBrowse),
        );
    }

    dialog
}

impl Application for App {
    /// Default async executor to use with the app.
    type Executor = executor::Default;

    /// Argument received
    type Flags = Flags;

    /// Message type specific to our [`App`].
    type Message = Message;

    /// The unique application ID to supply to the window manager.
    const APP_ID: &'static str = "io.github.IllyaYalovyy.Astrofarer";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Creates the application, and optionally emits command on initialize.
    fn init(mut core: Core, flags: Self::Flags) -> (Self, Task<Self::Message>) {
        core.window.context_is_overlay = false;
        match flags.mode {
            Mode::App => {
                core.window.show_context = flags.config.show_details;
            }
            Mode::Desktop => {
                core.window.content_container = false;
                core.window.show_window_menu = false;
                core.window.show_headerbar = false;
                core.window.sharp_corners = false;
                core.window.show_maximize = false;
                core.window.show_minimize = false;
                core.window.use_template = true;
            }
        }

        let app_themes = vec![fl!("match-desktop"), fl!("dark"), fl!("light")];

        let key_binds = key_binds(&match flags.mode {
            Mode::App => tab::Mode::App,
            Mode::Desktop => tab::Mode::Desktop,
        });

        // Create a dedicated thread for the compio runtime to handle operations on.
        // Supports io_uring on Linux, IOPC on Windows, and polling everywhere else.
        let (compio_tx, mut compio_rx) = mpsc::channel(1);
        let tokio_handle = tokio::runtime::Handle::current();
        std::thread::spawn(move || {
            let _tokio = tokio_handle.enter();
            compio::runtime::RuntimeBuilder::new()
                .build()
                .unwrap()
                .block_on(async move {
                    while let Some(task) = compio_rx.recv().await {
                        compio::runtime::spawn(task).detach();
                    }
                });
        });

        let about = crate::about::about(Self::APP_ID);

        if matches!(flags.mode, Mode::Desktop) {
            core.set_auto_blur(Auto::Window | Auto::Popup);
        }
        crate::scan::set_index_memory(flags.config.search_memory_mb);
        crate::scan::set_use_desktop_index(flags.config.use_desktop_index);
        crate::tab::set_search_contents(flags.config.search_contents);
        let mut app = Self {
            core,
            about,
            nav_bar_context_id: segmented_button::Entity::null(),
            nav_model: segmented_button::ModelBuilder::default().build(),
            trash_is_empty: true,
            trash_state_request: 0,
            trash_state_last_success: 0,
            tab_model: Tabs::default(),
            config_handler: flags.config_handler,
            state_handler: flags.state_handler,
            config: flags.config,
            state: flags.state,
            mode: flags.mode,
            app_themes,
            compio_tx,
            context_page: ContextPage::Preview(None, PreviewKind::Selected),
            dialog_pages: DialogPages::new(),
            dialog_text_input: widget::Id::new("Dialog Text Input"),
            key_binds,
            margin: FxHashMap::default(),
            mime_app_cache: MimeAppCache::new(),
            modifiers: Modifiers::empty(),
            mounter_items: FxHashMap::default(),
            places: Arc::default(),
            must_save_sort_names: false,
            network_drive_connecting: None,
            network_drive_input: String::new(),
            #[cfg(feature = "notify")]
            notification_opt: None,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            overlap: FxHashMap::default(),
            pending_operation_id: 0,
            pending_operations: BTreeMap::new(),
            progress_operations: BTreeSet::new(),
            progress_trackers: BTreeMap::new(),
            complete_operations: BTreeMap::new(),
            failed_operations: BTreeMap::new(),
            waiting_for_password: BTreeMap::new(),
            archive_tests: BTreeMap::new(),
            unshown_tests: BTreeSet::new(),
            scrollable_id: widget::Id::new("File Scrollable"),
            content_run: None,
            content_run_id: 0,
            content_verdicts: compare::Verdicts::default(),
            split_scrollable_id: widget::Id::new("File Scrollable 2"),
            search_id: widget::Id::new("File Search"),
            size: None,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            surface_ids: FxHashMap::default(),
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            surface_names: FxHashMap::default(),
            templates: Templates::default(),
            toasts: widget::toaster::Toasts::new(Message::CloseToast),
            watcher_opt: None,
            windows: FxHashMap::default(),
            nav_dnd_hover: None,
            tab_dnd_hover: None,
            type_select_prefix: String::new(),
            type_select_last_key: None,
            nav_drag_id: DragId::new(),
            tab_drag_id: DragId::new(),
            auto_scroll: None,
            git_wanted: FxHashSet::default(),
            git_reading: false,
            file_dialog_opt: None,
            clipboard_cache: ClipboardCache::Empty,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            layer_sizes: FxHashMap::default(),
        };

        app.templates.refresh();
        let mut commands = vec![
            app.update_config(),
            app.update(Message::CheckClipboard),
            app.refresh_trash_state(),
        ];

        for location in flags.locations {
            if let Some(path) = location.path_opt()
                && path.is_file()
                && let Some(parent) = path.parent()
            {
                commands.push(app.open_tab(
                    Location::Path(parent.to_path_buf()),
                    true,
                    Some(vec![path.clone()]),
                ));
                continue;
            }
            commands.push(app.open_tab(location, true, None));
        }
        for location in flags.uris {
            if let Some(e) = app.nav_model.iter().find(|e| {
                app.nav_model.data::<Location>(*e).is_some_and(
                    |l| matches!(l, Location::Network(uri, ..) if *uri == *location.as_str()),
                )
            }) {
                commands.push(cosmic::task::message(cosmic::Action::App(
                    Message::NetworkDriveOpenEntityAfterMount { entity: e },
                )));
            }
        }

        if app.tab_model.len() == 0 {
            if let Ok(current_dir) = env::current_dir() {
                commands.push(app.open_tab(Location::Path(current_dir), true, None));
            } else {
                commands.push(app.open_tab(Location::Path(home_dir()), true, None));
            }
        }

        (app, Task::batch(commands))
    }

    fn nav_bar(&self) -> Option<Element<'_, cosmic::Action<Self::Message>>> {
        if !self.core.nav_bar_active() {
            return None;
        }

        let nav_model = self.nav_model()?;

        let cosmic_theme::Spacing {
            space_s, space_xxs, ..
        } = theme::spacing();

        // What `widget::nav_bar` builds, with the favorite rows wrapped to be reorderable
        #[allow(unused_mut)]
        let mut buttons = segmented_button::vertical(nav_model)
            .on_activate(|entity| cosmic::Action::Cosmic(cosmic::app::Action::NavBar(entity)))
            .button_height(32)
            .button_padding([space_s, space_xxs, space_s, space_xxs])
            .button_spacing(space_xxs)
            .spacing(space_xxs)
            .style(theme::SegmentedButton::NavBar)
            .drag_id(self.nav_drag_id)
            .on_dnd_enter(|entity, _| cosmic::Action::App(Message::DndEnterNav(entity)))
            .on_dnd_leave(|_| cosmic::Action::App(Message::DndExitNav))
            .on_dnd_drop(|entity, data, action| {
                cosmic::Action::App(Message::DndDropNav(entity, data, action))
            })
            .on_context(|entity| cosmic::Action::App(Message::NavBarContext(entity)))
            .on_close(|entity| cosmic::Action::App(Message::NavBarClose(entity)))
            .on_middle_press(|entity| {
                cosmic::Action::App(Message::NavMenuAction(NavMenuAction::OpenInNewTab(entity)))
            })
            .context_menu(self.nav_context_menu())
            .close_icon(icon::from_name("media-eject-symbolic").size(16).icon());

        #[cfg(feature = "wayland")]
        {
            buttons = buttons
                .window_id_maybe(self.core().main_window_id())
                .on_surface_action(|action| cosmic::Action::Surface(action.flatten()))
        }

        let rows = nav_model
            .iter()
            .enumerate()
            .filter_map(|(position, entity)| {
                let FavoriteIndex(i) = nav_model.data::<FavoriteIndex>(entity)?;
                Some(FavoriteRow {
                    position,
                    entity,
                    favorite: self.config.favorites.get(*i)?.clone(),
                })
            })
            .collect();
        let buttons = Element::from(FavoriteRows {
            drag_id: buttons.get_drag_id(),
            content: buttons.into(),
            rows,
            on_move: |entity, change| cosmic::Action::App(Message::NavFavoriteMove(entity, change)),
            // Folders dropped between favorites become favorites there. Anything else is
            // left to the sidebar, which copies or moves it into the item under it.
            on_drop_between: |slot, data, mime| {
                let data = ClipboardPaste::try_from((data.to_vec(), mime.to_string())).ok()?;
                (!data.paths.is_empty() && data.paths.iter().all(|path| path.is_dir()))
                    .then(|| cosmic::Action::App(Message::NavFolderDrop(slot, data.paths)))
            },
            activated: |message| match message {
                cosmic::Action::Cosmic(cosmic::app::Action::NavBar(entity)) => Some(*entity),
                _ => None,
            },
        });

        let mut nav = widget::container(
            widget::scrollable(widget::container(buttons).padding(space_xxs))
                .class(cosmic::style::iced::Scrollable::Minimal)
                .height(Length::Fill),
        )
        .height(Length::Fill)
        .class(theme::Container::custom(widget::nav_bar::nav_bar_style));

        if !self.core.is_condensed() {
            nav = nav.max_width(280);
        }

        Some(Element::from(
            nav.width(Length::Shrink).height(Length::Fill),
        ))
    }

    fn nav_context_menu(&self) -> Option<Vec<widget::menu::Tree<cosmic::Action<Self::Message>>>> {
        let favorite_rows = self.nav_favorites();
        let items = self.nav_model.iter().map(|entity| {
            let favorite_index_opt = self.nav_model.data::<FavoriteIndex>(entity);
            let location_opt = self.nav_model.data::<Location>(entity);

            let mut items: Vec<widget::menu::Item<NavMenuAction, String>> = Vec::with_capacity(9);

            if self.nav_model.data::<SavedSearchIndex>(entity).is_some() {
                items.extend([
                    cosmic::widget::menu::Item::Button(
                        fl!("open-in-new-tab"),
                        None,
                        NavMenuAction::OpenInNewTab(entity),
                    ),
                    cosmic::widget::menu::Item::Button(
                        fl!("open-in-split-view"),
                        None,
                        NavMenuAction::OpenInSplitView(entity),
                    ),
                    cosmic::widget::menu::Item::Divider,
                    cosmic::widget::menu::Item::Button(
                        fl!("change-sidebar-label"),
                        None,
                        NavMenuAction::ChangeSidebarLabel(entity),
                    ),
                    cosmic::widget::menu::Item::Button(
                        fl!("remove-from-sidebar"),
                        None,
                        NavMenuAction::RemoveFromSidebar(entity),
                    ),
                ]);
                return items;
            }

            if location_opt
                .and_then(Location::path_opt)
                .is_some_and(|x| x.is_file())
            {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open"),
                    None,
                    NavMenuAction::Open(entity),
                ));
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("menu-open-with"),
                    None,
                    NavMenuAction::OpenWith(entity),
                ));
            } else {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open-in-new-tab"),
                    None,
                    NavMenuAction::OpenInNewTab(entity),
                ));
                if location_opt.is_some() {
                    items.push(cosmic::widget::menu::Item::Button(
                        fl!("open-in-split-view"),
                        None,
                        NavMenuAction::OpenInSplitView(entity),
                    ));
                }
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("open-in-new-window"),
                    None,
                    NavMenuAction::OpenInNewWindow(entity),
                ));
            }
            if let Some(path) = location_opt.and_then(Location::path_opt) {
                let selected_dir = usize::from(path.is_dir());
                let action_items: Vec<_> = self
                    .config
                    .context_actions
                    .iter()
                    .enumerate()
                    .filter(|(_, action)| action.matches_selection(1, selected_dir))
                    .map(|(i, action)| {
                        cosmic::widget::menu::Item::Button(
                            action.name.clone(),
                            None,
                            NavMenuAction::RunContextAction(entity, i),
                        )
                    })
                    .collect();

                if !action_items.is_empty() {
                    items.push(cosmic::widget::menu::Item::Divider);
                    items.extend(action_items);
                }
            }
            items.push(cosmic::widget::menu::Item::Divider);
            if matches!(location_opt, Some(Location::Path(..))) {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("show-details"),
                    None,
                    NavMenuAction::Preview(entity),
                ));
            }
            items.push(cosmic::widget::menu::Item::Divider);
            if let Some(row) = favorite_rows.iter().position(|&(e, _)| e == entity) {
                let move_item = |label, enabled, action| {
                    if enabled {
                        cosmic::widget::menu::Item::Button(label, None, action)
                    } else {
                        cosmic::widget::menu::Item::ButtonDisabled(label, None, action)
                    }
                };
                items.push(move_item(
                    fl!("move-up"),
                    row > 0,
                    NavMenuAction::MoveUp(entity),
                ));
                items.push(move_item(
                    fl!("move-down"),
                    row + 1 < favorite_rows.len(),
                    NavMenuAction::MoveDown(entity),
                ));
            }
            if favorite_index_opt.is_some() {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("change-sidebar-label"),
                    None,
                    NavMenuAction::ChangeSidebarLabel(entity),
                ));
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("remove-from-sidebar"),
                    None,
                    NavMenuAction::RemoveFromSidebar(entity),
                ));
            } else if location_opt
                .and_then(|location| self.config.new_network_favorite(location))
                .is_some()
            {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("add-to-sidebar"),
                    None,
                    NavMenuAction::AddToSidebar(entity),
                ));
            }

            if matches!(location_opt, Some(Location::Recents)) && has_recents() {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("clear-recents-history"),
                    None,
                    NavMenuAction::ClearRecents,
                ));
            }

            if matches!(location_opt, Some(Location::Trash)) && !self.trash_is_empty {
                items.push(cosmic::widget::menu::Item::Button(
                    fl!("empty-trash"),
                    None,
                    NavMenuAction::EmptyTrash,
                ));
            }
            items
        });

        Some(cosmic::widget::menu::nav_context(
            &HashMap::new(),
            items.collect(),
        ))
    }

    fn nav_model(&self) -> Option<&segmented_button::SingleSelectModel> {
        match self.mode {
            Mode::App => Some(&self.nav_model),
            Mode::Desktop => None,
        }
    }

    fn on_nav_select(&mut self, entity: Entity) -> Task<Self::Message> {
        self.nav_model.activate(entity);
        if let Some(search) = self.nav_saved_search(entity) {
            // A new run, so that it lists what matches now
            let show_hidden = self
                .tab_model
                .data::<Tab>(self.tab_model.active())
                .map_or(self.config.tab.show_hidden, |tab| tab.config.show_hidden);
            let location = search.location(show_hidden);
            return self.update(Message::TabMessage(None, tab::Message::Location(location)));
        }
        if let Some(location) = self.nav_model.data::<Location>(entity) {
            let should_open = match location {
                #[cfg(feature = "gvfs")]
                Location::Network(uri, name, Some(path))
                    if !path.try_exists().unwrap_or_default() =>
                {
                    let mut found = false;

                    if let Some(key) = self
                        .mounter_items
                        .iter()
                        .find_map(|(k, items)| {
                            items.iter().find_map(|item| {
                                found |= item.path().is_some_and(|p| path.starts_with(&p))
                                    || item.name() == *name
                                    || item.uri() == *uri;
                                (!item.is_mounted() && found).then_some(*k)
                            })
                        })
                        .or(if found {
                            None
                        } else {
                            self.mounter_items.keys().copied().next()
                        })
                        && let Some(mounter) = MOUNTERS.get(&key)
                    {
                        return mounter.network_drive(uri.clone()).map(move |mounted| {
                            if mounted {
                                cosmic::Action::App(Message::NetworkDriveOpenEntityAfterMount {
                                    entity,
                                })
                            } else {
                                cosmic::action::none()
                            }
                        });
                    }

                    log::warn!(
                        "failed to open favorite, path does not exist: {}",
                        path.display()
                    );
                    return self.push_dialog(
                        DialogPage::FavoritePathError { path: path.clone() },
                        Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                    );
                }
                Location::Path(path) | Location::Network(_, _, Some(path)) => {
                    match path.try_exists() {
                        Ok(true) => true,
                        Ok(false) => {
                            log::warn!(
                                "failed to open favorite, path does not exist: {}",
                                path.display()
                            );
                            return self.push_dialog(
                                DialogPage::FavoritePathError { path: path.clone() },
                                Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                            );
                        }
                        Err(err) => {
                            log::warn!(
                                "failed to open favorite for path: {}, {}",
                                path.display(),
                                err
                            );
                            return self.push_dialog(
                                DialogPage::FavoritePathError { path: path.clone() },
                                Some(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                            );
                        }
                    }
                }

                _ => true,
            };

            if should_open {
                let message = Message::TabMessage(None, tab::Message::Location(location.clone()));
                return self.update(message);
            }
        }
        if let Some(data) = self.nav_model.data::<MounterData>(entity)
            && let Some(mounter) = MOUNTERS.get(&data.0)
        {
            return mounter
                .mount(data.1.clone())
                .map(|()| cosmic::action::none());
        }
        Task::none()
    }

    fn on_app_exit(&mut self) -> Option<Message> {
        Some(Message::WindowClose)
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Self::Message> {
        Some(Message::WindowCloseRequested(id))
    }

    fn on_context_drawer(&mut self) -> Task<Self::Message> {
        if let ContextPage::Preview(..) = self.context_page {
            // Persist state of preview page
            if self.core.window.show_context != self.config.show_details {
                return self.update(Message::Preview(None));
            }
        }
        Task::none()
    }

    fn on_escape(&mut self) -> Task<Self::Message> {
        let entity = self.tab_model.active();

        // Close dialog if open
        if let Some((page, task)) = self.dialog_pages.pop_front() {
            return Task::batch([task, self.dialog_dismissed(&page)]);
        }

        // Close gallery mode if open
        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
            && tab.gallery
        {
            tab.gallery = false;
            return Task::none();
        }

        // Close menus and context panes in order per message
        // Why: It'd be weird to close everything all at once
        // Usually, the Escape key (for example) closes menus and panes one by one instead
        // of closing everything on one press
        if self.core.window.show_context {
            self.set_show_context(false);
            return cosmic::task::message(cosmic::action::app(Message::SetShowDetails(false)));
        }
        if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
            if tab.edit_location.is_some() {
                tab.edit_location = None;
                return Task::none();
            }

            let had_focused_button = tab.select_focus_id().is_some();
            if tab.select_none() {
                if had_focused_button {
                    // Unfocus if there was a focused button
                    return widget::button::focus(widget::Id::unique());
                }
                return Task::none();
            }
        }

        if self.search_get().is_some() {
            // Close search if open
            return self.search_set_active(None);
        }

        Task::none()
    }

    /// Handle application events here.
    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        macro_rules! config_set {
            ($name: ident, $value: expr) => {
                match &self.config_handler {
                    Some(config_handler) => {
                        match paste::paste! { self.config.[<set_ $name>](config_handler, $value) } {
                            Ok(_) => {}
                            Err(err) => {
                                log::warn!(
                                    "failed to save config {:?}: {}",
                                    stringify!($name),
                                    err
                                );
                            }
                        }
                    }
                    None => {
                        self.config.$name = $value;
                        log::warn!(
                            "failed to save config {:?}: no config handler",
                            stringify!($name)
                        );
                    }
                }
            };
        }

        match message {
            Message::AvailableSpace(entity, path, space) => {
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    tab.set_available_space(path, space);
                }
            }
            Message::ReadGitBadges => return self.read_git_badges(),
            Message::GitBadges(folders, badges) => {
                self.git_reading = false;
                let entities: Box<[_]> = self.tab_model.iter().collect();
                for entity in entities {
                    if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                        tab.set_git_badges(&folders, &badges);
                    }
                }
                return self.read_git_badges();
            }
            Message::AddToSidebar(entity_opt) => {
                let mut favorites = self.config.favorites.clone();
                // Without an entity, the selection of the active tab is used
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());

                for path in self.selected_paths(entity_opt) {
                    let is_network = self.tab_model.data::<Tab>(entity).and_then(|tab| {
                        let in_current_tab = tab
                            .location
                            .path_opt()
                            .zip(path.parent())
                            .is_some_and(|(t_path, parent)| parent == t_path);
                        let tab = if in_current_tab {
                            self.tab_model
                                .data::<Tab>(self.tab_model.active())
                                .unwrap_or(tab)
                        } else {
                            tab
                        };

                        let name = Location::Path(path.clone()).title();
                        if let Location::Network(uri, _, _) = tab
                            .items_opt
                            .as_ref()
                            .and_then(|items| items.iter().find(|&i| i.path_opt() == Some(&path)))
                            .unwrap()
                            .location_opt
                            .as_ref()
                            .unwrap()
                        {
                            Some((uri.clone(), name, path.clone()))
                        } else {
                            None
                        }
                    });
                    let name = Location::Path(path.clone()).title();
                    let favorite = if let Some((uri, _, _)) = is_network.clone() {
                        Favorite::Network { uri, name, path }
                    } else {
                        Favorite::from_path(path)
                    };
                    let favorite_path = favorite.path_opt();
                    if !favorites.iter().any(|f| f.path_opt() == favorite_path) {
                        favorites.push(favorite);
                    }
                }
                config_set!(favorites, favorites);
                return self.update_config();
            }
            Message::AppTheme(app_theme) => {
                config_set!(app_theme, app_theme);
                return self.update_config();
            }
            Message::Compress(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                if let Some(current_path) = paths.first()
                    && let Some(parent) = current_path.parent()
                    // A dot in a folder name does not start an extension
                    && let Some(suggested) = if current_path.is_dir() {
                        current_path.file_name()
                    } else {
                        current_path.file_stem()
                    }
                {
                    let to = parent.to_path_buf();
                    let name = suggested.to_str().unwrap_or_default().to_string();
                    let archive_type = ArchiveType::default();
                    return self.push_dialog(
                        DialogPage::Compress {
                            paths,
                            to,
                            name,
                            archive_type,
                            level: CompressionLevel::default(),
                            threads: CompressionThreads::default(),
                            password: Password::default(),
                            confirm: Password::default(),
                        },
                        Some(self.dialog_text_input.clone()),
                    );
                }
            }
            Message::Config(mut config) => {
                // Show details and military time are preserved for existing instances
                config.show_details = self.config.show_details;
                config.tab.military_time = self.config.tab.military_time;
                // Our own writes come back unchanged; rebuilding the sidebar for them
                // would take the keyboard focus off a favorite that was just moved
                if config != self.config {
                    log::info!("update config");
                    self.config = config;
                    return self.update_config();
                }
            }
            Message::Copy(entity_opt) => {
                if let Some(entity) = entity_opt
                    && let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                {
                    tab.refresh_cut(&[]);
                }
                let paths = self.selected_paths(entity_opt);
                self.clipboard_cache = ClipboardCache::Files(ClipboardPaste {
                    paths: paths.map(|p| p.to_path_buf()).collect(),
                    kind: ClipboardKind::Copy,
                });
                let contents =
                    ClipboardCopy::new(ClipboardKind::Copy, self.selected_paths(entity_opt));
                return clipboard::write_data(contents);
            }
            Message::CopyPath(entity_opt) => {
                let paths = self.selected_paths(entity_opt);
                let path_strings: Vec<String> =
                    paths.into_iter().map(|p| p.display().to_string()).collect();
                let text = path_strings.join("\n");
                return clipboard::write(text);
            }
            Message::CopyTo(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.copy_to(&selected_paths);
            }
            Message::CopyToResult(result) => {
                if let Some((paths, to)) = self.take_dialog_destination(result) {
                    let kind = ClipboardKind::Copy;
                    let paths = paths.into_vec();
                    return self.update(Message::PasteContents(to, ClipboardPaste { kind, paths }));
                }
            }
            Message::Cut(entity_opt) => {
                self.set_cut(entity_opt);
                let paths = self.selected_paths(entity_opt);
                self.clipboard_cache = ClipboardCache::Files(ClipboardPaste {
                    paths: paths.map(|p| p.to_path_buf()).collect(),
                    kind: ClipboardKind::Cut { is_dnd: false },
                });
                let contents = ClipboardCopy::new(
                    ClipboardKind::Cut { is_dnd: false },
                    self.selected_paths(entity_opt),
                );

                return clipboard::write_data(contents);
            }
            Message::CloseToast(id) => {
                self.toasts.remove(id);
            }
            Message::CosmicSettings(arg) => {
                let mut command = process::Command::new("cosmic-settings");
                command.arg(arg);
                match spawn_detached(&mut command) {
                    Ok(()) => {}
                    Err(err) => {
                        log::warn!("failed to run cosmic-settings {arg}: {err}");
                    }
                }
            }
            Message::Delete(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    if tab.location.is_trash() {
                        if let Some(items) = tab.items_opt() {
                            let mut trash_items = Vec::new();
                            for item in items {
                                if item.state.selected {
                                    if let ItemMetadata::Trash { entry, .. } = &item.metadata {
                                        trash_items.push(entry.clone());
                                    } else {
                                        //TODO: error on trying to permanently delete non-trash file?
                                    }
                                }
                            }
                            if !trash_items.is_empty() {
                                return self.update(Message::DialogPush(
                                    DialogPage::DeleteTrash { items: trash_items },
                                    Some(DELETE_TRASH_BUTTON_ID.clone()),
                                ));
                            }
                        }
                    } else {
                        let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                        if !paths.is_empty() {
                            return self.delete(paths);
                        }
                    }
                }
            }
            Message::DesktopConfig(config) => {
                if config != self.config.desktop {
                    config_set!(desktop, config);
                    return self.update_desktop();
                }
            }
            Message::DesktopViewOptions => {
                let mut settings = window::Settings {
                    decorations: true,
                    min_size: Some(Size::new(360.0, 180.0)),
                    resizable: true,
                    size: Size::new(480.0, 444.0),
                    transparent: true,
                    ..Default::default()
                };

                #[cfg(target_os = "linux")]
                {
                    settings.platform_specific.application_id = crate::dialog::DIALOG_APP_ID.into();
                }

                let (id, command) = window::open(settings);
                self.windows
                    .insert(id, Window::new(WindowKind::DesktopViewOptions));
                return command.map(|_id| cosmic::action::none());
            }
            Message::DesktopDialogs(show) => {
                if matches!(self.mode, Mode::Desktop) {
                    if show {
                        let mut settings = window::Settings {
                            decorations: false,
                            level: window::Level::AlwaysOnTop,
                            max_size: Some(Size::new(1280.0, 640.0)),
                            min_size: Some(Size::new(320.0, 180.0)),
                            position: window::Position::Centered,
                            resizable: false,
                            size: Size::new(640.0, 320.0),
                            transparent: true,
                            ..Default::default()
                        };

                        #[cfg(target_os = "linux")]
                        {
                            settings.platform_specific.application_id =
                                crate::dialog::DIALOG_APP_ID.into();
                        }

                        let (id, command) = window::open(settings);
                        self.windows
                            .insert(id, Window::new(WindowKind::Dialogs(widget::Id::unique())));
                        return command.map(|_id| cosmic::Action::None);
                    }

                    let tasks = self
                        .windows
                        .iter()
                        .filter(|(_, window)| matches!(window.kind, WindowKind::Dialogs(_)))
                        .map(|(id, _)| window::close(*id));
                    return Task::batch(tasks);
                }
            }
            Message::DialogCancel => {
                if let Some((page, task)) = self.dialog_pages.pop_front() {
                    let task = Task::batch([task, self.dialog_dismissed(&page)]);
                    if matches!(page, DialogPage::OpenWith { .. }) {
                        close_open_with(
                            &mut self.mime_app_cache,
                            page,
                            OpenWithClose::Cancel,
                            spawn_detached,
                        );
                    }
                    return task;
                }
            }
            Message::DialogComplete => {
                // Enter in a field can still reach here; the dialog stays open to fix the typo
                if let Some(DialogPage::Compress {
                    archive_type,
                    password,
                    confirm,
                    ..
                }) = self.dialog_pages.front()
                    && passwords_differ(*archive_type, password, confirm)
                {
                    return Task::none();
                }
                if let Some((dialog_page, task)) = self.dialog_pages.pop_front() {
                    let mut tasks = vec![task];
                    match dialog_page {
                        DialogPage::Compress {
                            paths,
                            to,
                            name,
                            archive_type,
                            level,
                            threads,
                            password: Password(password),
                            confirm: _,
                        } => {
                            let extension = archive_type.extension();
                            let name = format!("{name}{extension}");
                            let to = to.join(name);
                            // Only a ZIP is encrypted. A password typed and then erased means
                            // no password.
                            let encrypt = archive_type == ArchiveType::Zip && !password.is_empty();
                            tasks.push(self.operation(Operation::Compress {
                                paths: paths.into_vec(),
                                to,
                                archive_type,
                                level,
                                threads,
                                password: encrypt.then_some(Password(password)),
                            }));
                        }
                        DialogPage::EmptyTrash => {
                            tasks.push(self.operation(Operation::EmptyTrash));
                        }
                        DialogPage::FailedOperation(id) => {
                            log::warn!("TODO: retry operation {id}");
                        }
                        DialogPage::FailedOperations(_ids) => {
                            log::warn!("TODO: retry operations");
                        }
                        DialogPage::TestResults(_ids) => {}
                        DialogPage::ExtractPassword { id, password } => {
                            let (mut new_op, _) = self.waiting_for_password.remove(&id).unwrap();
                            match &mut new_op {
                                Operation::Extract {
                                    password: saved, ..
                                }
                                | Operation::Verify {
                                    password: saved, ..
                                } => {
                                    *saved = Some(password);
                                }
                                _ => unreachable!(),
                            }
                            tasks.push(self.operation(new_op));
                        }
                        DialogPage::MountError {
                            mounter_key,
                            item,
                            error: _,
                        } => {
                            if let Some(mounter) = MOUNTERS.get(&mounter_key) {
                                tasks.push(mounter.mount(item).map(|()| cosmic::action::none()));
                            }
                        }
                        DialogPage::NetworkAuth {
                            mounter_key: _,
                            uri: _,
                            auth,
                            auth_tx,
                        } => {
                            tasks.push(Task::future(async move {
                                auth_tx.send(auth).await.unwrap();
                                cosmic::action::none()
                            }));
                        }
                        DialogPage::NetworkError {
                            mounter_key: _,
                            uri,
                            error: _,
                        } => {
                            tasks.push(self.update(Message::NetworkDriveInput(uri)));
                            tasks.push(self.update(Message::NetworkDriveSubmit));
                        }
                        DialogPage::NewItem { parent, name, dir } => {
                            let path = parent.join(name);
                            tasks.push(self.operation(if dir {
                                Operation::NewFolder { path }
                            } else {
                                Operation::NewFile { path }
                            }));
                        }
                        DialogPage::RunContextAction { action, paths } => {
                            context_action::run(&self.config.context_actions, action, &paths);
                        }
                        page @ DialogPage::OpenWith { .. } => {
                            if let Some((path, app, result)) = close_open_with(
                                &mut self.mime_app_cache,
                                page,
                                OpenWithClose::Open,
                                spawn_detached,
                            ) {
                                match result {
                                    Ok(()) => {
                                        if self.config.show_recents {
                                            let _ = recently_used_xbel::update_recently_used(
                                                &path,
                                                Self::APP_ID.to_string(),
                                                "astrofarer".to_string(),
                                                None,
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        log::warn!(
                                            "failed to open {} with {:?}: {}",
                                            path.display(),
                                            app.id,
                                            err
                                        );
                                    }
                                }
                            }
                        }
                        DialogPage::PermanentlyDelete { paths } => {
                            tasks.push(self.operation(Operation::PermanentlyDelete { paths }));
                        }
                        DialogPage::DeleteTrash { items } => {
                            tasks.push(self.operation(Operation::DeleteTrash { items }));
                        }
                        DialogPage::SaveSearch {
                            mut search,
                            replace,
                        } => {
                            search.name = search.name.trim().to_string();
                            if !search.name.is_empty() && self.save_search(search, replace) {
                                tasks.push(self.update_config());
                            }
                        }
                        DialogPage::ChangeSidebarLabel { favorite, label } => {
                            let mut favorites = self.config.favorites.clone();
                            if let Some(entry) = favorites.iter_mut().find(|f| **f == favorite) {
                                *entry = favorite.with_label(label.trim());
                                config_set!(favorites, favorites);
                                tasks.push(self.update_config());
                            }
                        }
                        DialogPage::RenameItem {
                            from, parent, name, ..
                        } => {
                            let to = parent.join(name);
                            tasks.push(self.operation(Operation::Rename { from, to }));
                        }
                        DialogPage::Replace { .. } => {
                            log::warn!("replace dialog should be completed with replace result");
                        }
                        DialogPage::SetExecutableAndLaunch { path } => {
                            tasks.push(self.operation(Operation::SetExecutableAndLaunch { path }));
                        }
                        DialogPage::CompareContents => {
                            tasks.push(self.stop_content_compare());
                        }
                        DialogPage::SyncPreview(plan) => {
                            // Each copy asks before replacing, as any other copy does
                            for (to, paths) in plan.batches() {
                                tasks.push(self.operation(Operation::Copy {
                                    paths,
                                    to,
                                    verify: self.config.verify_copies,
                                }));
                            }
                        }
                        DialogPage::FavoritePathError { path } => {
                            let mut favorites = self.config.favorites.clone();
                            if let Some(i) = favorites
                                .iter()
                                .position(|f| f.path_opt().as_ref() == Some(&path))
                            {
                                favorites.remove(i);
                                config_set!(favorites, favorites);
                                tasks.push(self.update_config());
                            }
                        }
                    }
                    return Task::batch(tasks);
                }
            }
            Message::DialogPush(dialog_page, focused_id) => {
                return self.push_dialog(dialog_page, focused_id);
            }
            Message::DialogUpdate(dialog_page) => {
                self.dialog_pages.update_front(dialog_page);
            }
            Message::DialogUpdateComplete(dialog_page) => {
                return Task::batch([
                    self.update(Message::DialogUpdate(dialog_page)),
                    self.update(Message::DialogComplete),
                ]);
            }
            Message::ExtractHere(entity_opt) => {
                // Each archive is extracted next to itself. Search results and Recents list
                // files from several folders.
                let mut folders = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
                for path in self.selected_paths(entity_opt) {
                    if let Some(parent) = path.parent() {
                        folders.entry(parent.to_path_buf()).or_default().push(path);
                    }
                }
                if !folders.is_empty() {
                    let operations = folders
                        .into_iter()
                        .map(|(to, paths)| Operation::Extract {
                            paths: paths.into(),
                            to,
                            password: None,
                            progress: Default::default(),
                        })
                        .collect();
                    // Joined: completing one at a time, each would find the other's archive
                    // still selected and leave the view as it is
                    return self.join_operations(operations);
                }
            }
            Message::ExtractTo(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.extract_to(&selected_paths);
            }
            Message::ExtractToResult(result) => {
                if let Some((paths, to)) = self.take_dialog_destination(result) {
                    return self.operation(Operation::Extract {
                        paths,
                        to,
                        password: None,
                        progress: Default::default(),
                    });
                }
            }
            Message::VerifyArchive(entity_opt) => {
                // One check per archive, so that each gets its own result and password
                let paths: Vec<_> = self.selected_paths(entity_opt).collect();
                return Task::batch(paths.into_iter().map(|path| {
                    self.operation(Operation::Verify {
                        path,
                        password: None,
                    })
                }));
            }
            Message::FileDialogMessage(dialog_message) => {
                if let Some(dialog) = &mut self.file_dialog_opt {
                    return dialog.update(dialog_message);
                }
            }
            Message::Key(window_id, modifiers, key, physical_key, text) => {
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                let in_surface_ids = self.surface_ids.values().any(|id| *id == window_id);
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                let in_surface_ids = false;
                if self.core.main_window_id() == Some(window_id) || in_surface_ids {
                    let entity = self.tab_model.active();
                    for (key_bind, action) in &self.key_binds {
                        if key_bind.matches(modifiers, &key, Some(&physical_key)) {
                            return self.update(action.message(Some(entity)));
                        }
                    }

                    // Uncaptured keys with only shift modifiers go to the search or location box
                    if matches!(self.mode, Mode::App)
                        && !modifiers.logo()
                        && !modifiers.control()
                        && !modifiers.alt()
                        && matches!(key, Key::Character(_))
                        && let Some(text) = text
                    {
                        match self.config.type_to_search {
                            TypeToSearch::Recursive => {
                                let mut term = self.search_get().unwrap_or_default().to_string();
                                term.push_str(&text);
                                return self.search_set_active(Some(term));
                            }
                            TypeToSearch::EnterPath => {
                                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                                    let location = tab
                                        .edit_location
                                        .as_ref()
                                        .map_or_else(|| &tab.location, |x| &x.location);
                                    // Try to add text to end of location
                                    if let Location::Network(uri, ..) = location {
                                        let mut uri_string = uri.clone();
                                        uri_string.push_str(&text);
                                        tab.edit_location =
                                            Some(location.with_uri(uri_string).into());
                                    } else if let Some(path) = location.path_opt() {
                                        let mut path_string = path.to_string_lossy().into_owned();
                                        path_string.push_str(&text);
                                        tab.edit_location =
                                            Some(location.with_path(path_string.into()).into());
                                    }
                                }
                            }
                            TypeToSearch::SelectByPrefix => {
                                // Reset buffer if timeout elapsed
                                if let Some(last_key) = self.type_select_last_key
                                    && last_key.elapsed() >= tab::TYPE_SELECT_TIMEOUT
                                {
                                    self.type_select_prefix.clear();
                                }

                                // Accumulate character and select
                                self.type_select_prefix.push_str(&text.to_lowercase());
                                self.type_select_last_key = Some(Instant::now());

                                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                                    tab.select_by_prefix(&self.type_select_prefix);
                                    if let Some(offset) = tab.select_focus_scroll() {
                                        return scrollable::scroll_to(
                                            tab.scrollable_id.clone(),
                                            AbsoluteOffset {
                                                x: Some(offset.x),
                                                y: Some(offset.y),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Message::MaybeExit => {
                if self.core.main_window_id().is_none() && self.pending_operations.is_empty() {
                    process::exit(0);
                }
            }
            Message::LaunchUrl(url) => match open::that_detached(&url) {
                Ok(()) => {}
                Err(err) => {
                    log::warn!("failed to open {url:?}: {err}");
                }
            },
            Message::ModifiersChanged(window_id, modifiers) => {
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                let in_surface_ids = self.surface_ids.values().any(|id| *id == window_id);
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                let in_surface_ids = false;
                if self.core.main_window_id() == Some(window_id) || in_surface_ids {
                    self.modifiers = modifiers;
                }
                if let Some(window) = self.windows.get_mut(&window_id) {
                    window.modifiers = modifiers;
                }
            }
            Message::MounterItems(mounter_key, mounter_items) => {
                // Check for unmounted folders
                let mut unmounted = Vec::new();
                if let Some(old_items) = self.mounter_items.get(&mounter_key) {
                    for old_item in old_items {
                        if let Some(old_path) = old_item.path()
                            && old_item.is_mounted()
                        {
                            let mut still_mounted = false;
                            for item in &mounter_items {
                                if let Some(path) = item.path()
                                    && path == old_path
                                    && item.is_mounted()
                                {
                                    still_mounted = true;
                                    break;
                                }
                            }
                            if !still_mounted {
                                unmounted.push(old_path);
                            }
                        }
                    }
                }

                // Go back to home in any tabs that were unmounted
                let mut commands = Vec::new();
                {
                    let home_location = Location::Path(home_dir());
                    let entities: Box<[_]> = self.tab_model.iter().collect();
                    for entity in entities {
                        let title_opt = self.tab_model.data_mut::<Tab>(entity).and_then(|tab| {
                            unmounted
                                .iter()
                                .any(|unmounted| {
                                    tab.location
                                        .path_opt()
                                        .is_some_and(|location| location.starts_with(unmounted))
                                })
                                .then(|| {
                                    tab.change_location(&home_location, None);
                                    tab.title()
                                })
                        });
                        if let Some(title) = title_opt {
                            self.tab_model.text_set(entity, title);
                            commands.push(self.update_tab(entity, home_location.clone(), None));
                        }
                    }
                    if !commands.is_empty() {
                        commands.push(self.update_title());
                        commands.push(self.update_watcher());
                    }
                }

                // Insert new items
                self.mounter_items.insert(mounter_key, mounter_items);

                // Update nav bar
                //TODO: this could change favorites IDs while they are in use
                self.update_nav_model();

                // Update desktop tabs
                commands.push(self.update_desktop());

                return Task::batch(commands);
            }
            Message::MountResult(mounter_key, item, res) => match res {
                Ok(true) => {
                    log::info!("connected to {item:?}");
                    // Automatically navigate to the mounted location
                    if let Some(path) = item.path() {
                        let location = if item.is_remote() {
                            Location::Network(item.uri(), item.name(), Some(path))
                        } else {
                            Location::Path(path)
                        };
                        let message = Message::TabMessage(None, tab::Message::Location(location));
                        return self.update(message);
                    }
                }
                Ok(false) => {
                    log::info!("cancelled connection to {item:?}");
                }
                Err(error) => {
                    log::warn!("failed to connect to {item:?}: {error}");
                    return self.push_dialog(
                        DialogPage::MountError {
                            mounter_key,
                            item,
                            error,
                        },
                        Some(MOUNT_ERROR_TRY_AGAIN_BUTTON_ID.clone()),
                    );
                }
            },
            Message::Mouse(window_id, _button) => {
                if self.core.main_window_id() == Some(window_id) {
                    return Task::none();
                }
            }
            Message::MoveTo(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.move_to(&selected_paths);
            }
            Message::MoveToResult(result) => {
                if let Some((paths, to)) = self.take_dialog_destination(result) {
                    let kind = ClipboardKind::Cut { is_dnd: false };
                    let paths = paths.into_vec();
                    return self.update(Message::PasteContents(to, ClipboardPaste { kind, paths }));
                }
            }
            Message::NetworkAuth(mounter_key, uri, auth, auth_tx) => {
                return self.push_dialog(
                    DialogPage::NetworkAuth {
                        mounter_key,
                        uri,
                        auth,
                        auth_tx,
                    },
                    Some(self.dialog_text_input.clone()),
                );
            }
            Message::NetworkDriveInput(input) => {
                self.network_drive_input = input;
            }
            Message::NetworkDriveSubmit => {
                if let Some((mounter_key, mounter)) = MOUNTERS.iter().next() {
                    self.network_drive_connecting =
                        Some((*mounter_key, self.network_drive_input.clone()));
                    return mounter
                        .network_drive(self.network_drive_input.clone())
                        .map(|_| cosmic::action::none());
                }
                log::warn!(
                    "no mounter found for connecting to {:?}",
                    self.network_drive_input
                );
            }
            Message::NetworkResult(mounter_key, uri, res) => {
                if self
                    .network_drive_connecting
                    .as_ref()
                    .is_some_and(|(m, u)| *m == mounter_key && *u == uri)
                {
                    self.network_drive_connecting = None;
                }
                match res {
                    Ok(true) => {
                        log::info!("connected to {uri:?}");
                        if matches!(self.context_page, ContextPage::NetworkDrive) {
                            self.set_show_context(false);
                        }
                    }
                    Ok(false) => {
                        log::info!("cancelled connection to {uri:?}");
                    }
                    Err(error) => {
                        log::warn!("failed to connect to {uri:?}: {error}");
                        return self.dialog_pages.push_back(DialogPage::NetworkError {
                            mounter_key,
                            uri,
                            error,
                        });
                    }
                }
            }
            Message::NewFromTemplate(entity_opt, generation, index) => {
                let Some(template) = self.templates.get(generation, index) else {
                    log::warn!("the templates changed since the menu was built");
                    return Task::none();
                };
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(to) = tab.location.path_opt()
                {
                    return self.operation(Operation::NewFromTemplate {
                        template: template.to_path_buf(),
                        to: to.clone(),
                    });
                }
            }
            Message::NewItem(entity_opt, dir) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(path) = tab.location.path_opt()
                {
                    return Task::batch([
                        self.dialog_pages.push_back(DialogPage::NewItem {
                            parent: path.clone(),
                            name: String::new(),
                            dir,
                        }),
                        widget::text_input::focus(self.dialog_text_input.clone()),
                    ]);
                }
            }
            #[cfg(feature = "notify")]
            Message::Notification(notification) => {
                self.notification_opt = Some(notification);
            }
            Message::NotifyEvents(events) => {
                log::debug!("{events:?}");

                self.for_each_tab(|tab| {
                    tab.folder_sizes.get_mut().invalidate_events(&events);
                    tab.invalidate_dir_size_events(&events);
                });

                let mut needs_reload = Vec::new();
                // Files whose contents changed affect the available space and Git badges too
                let mut changed_in_place = Vec::new();
                let entities: Box<[_]> = self.tab_model.iter().collect();
                let listing_paths: FxHashSet<_> = entities
                    .iter()
                    .filter_map(|entity| {
                        self.tab_model
                            .data::<Tab>(*entity)?
                            .location
                            .path_opt()
                            .cloned()
                    })
                    .collect();
                for entity in entities {
                    if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                        let Some(path) = tab.location.path_opt().cloned() else {
                            continue;
                        };
                        let mut contains_change = false;
                        let mut touched = false;
                        for event in &events {
                            for event_path in &event.paths {
                                // Watches added for Details must not restart a search.
                                if matches!(tab.location, Location::Search(..))
                                    && !listing_paths.contains(event_path)
                                    && !event_path
                                        .parent()
                                        .is_some_and(|parent| listing_paths.contains(parent))
                                {
                                    continue;
                                }
                                if event_path.starts_with(&path) {
                                    touched = true;
                                    if let notify::EventKind::Modify(
                                        notify::event::ModifyKind::Metadata(_)
                                        | notify::event::ModifyKind::Data(_),
                                    ) = event.kind
                                    {
                                        tab.refresh_notified_item(event_path);
                                    } else {
                                        // Any other events reload the whole tab
                                        contains_change = true;
                                        break;
                                    }
                                }
                            }
                        }
                        // A new date or size may move a selected item into a collapsed
                        // section
                        tab.deselect_collapsed();
                        if contains_change {
                            needs_reload.push((entity, tab.location.clone()));
                        } else if touched {
                            changed_in_place.push(entity);
                        }
                    }
                }

                let mut commands = vec![self.update_watcher()];
                for entity in changed_in_place {
                    commands.push(self.query_available_space(entity));
                    commands.push(self.want_git_badges(entity));
                }
                commands.extend(
                    needs_reload
                        .into_iter()
                        .map(|(entity, location)| self.update_tab(entity, location, None)),
                );
                return Task::batch(commands);
            }
            Message::NotifyWatcher(mut watcher_wrapper) => match watcher_wrapper.watcher_opt.take()
            {
                Some(watcher) => {
                    self.watcher_opt = Some((watcher, FxHashSet::default()));
                    return self.update_watcher();
                }
                None => {
                    log::warn!("message did not contain notify watcher");
                }
            },
            Message::OpenTerminal(entity_opt) => {
                if let Some(terminal) = self.mime_app_cache.terminal() {
                    let mut paths = Box::from([]);
                    let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                    if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                        && let Some(path) = tab.location.path_opt()
                    {
                        if let Some(items) = tab.items_opt() {
                            paths = items
                                .iter()
                                .filter_map(|item| {
                                    if item.state.selected {
                                        item.path_opt()
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                        }
                        if paths.is_empty() {
                            paths = Box::from([path]);
                        }
                    }
                    for path in paths {
                        if let Some(mut command) = terminal
                            .command::<&str>(&[])
                            .and_then(|v| v.into_iter().next())
                        {
                            command.current_dir(path);
                            if let Err(err) = spawn_detached(&mut command) {
                                log::warn!(
                                    "failed to open {} with terminal {:?}: {}",
                                    path.display(),
                                    terminal.id,
                                    err
                                );
                            }
                        } else {
                            log::warn!("failed to get command for {:?}", terminal.id);
                        }
                    }
                }
            }
            Message::OpenInNewTab(entity_opt) => {
                let selected_paths: Box<[_]> = self
                    .selected_paths(entity_opt)
                    .filter(|p| p.is_dir())
                    .collect();
                return Task::batch(
                    selected_paths
                        .into_iter()
                        .map(|path| self.open_tab(Location::Path(path), false, None)),
                );
            }
            Message::OpenInNewWindow(entity_opt) => match env::current_exe() {
                Ok(exe) => self
                    .selected_paths(entity_opt)
                    .filter(|p| p.is_dir())
                    .for_each(|path| match process::Command::new(&exe).arg(path).spawn() {
                        Ok(_child) => {}
                        Err(err) => {
                            log::error!("failed to execute {}: {}", exe.display(), err);
                        }
                    }),
                Err(err) => {
                    log::error!("failed to get current executable path: {err}");
                }
            },
            Message::OpenItemLocation(entity_opt) => {
                // The shortcut reaches here from any tab; only results from elsewhere qualify
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if !self
                    .tab_model
                    .data::<Tab>(entity)
                    .is_some_and(Tab::offers_item_location)
                {
                    return Task::none();
                }
                // One new tab per folder, selecting results by full path, never by name.
                // The search tab itself is left as it was.
                let mut folders: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
                for path in self.selected_paths(Some(entity)) {
                    let Some(parent) = path.parent().map(Path::to_path_buf) else {
                        continue;
                    };
                    match folders.iter_mut().find(|(folder, _)| *folder == parent) {
                        Some((_, paths)) => paths.push(path),
                        None => folders.push((parent, vec![path])),
                    }
                }
                return Task::batch(folders.into_iter().map(|(folder, paths)| {
                    self.open_tab(Location::Path(folder), true, Some(paths))
                }));
            }
            Message::OpenWithBrowse => match self.dialog_pages.pop_front() {
                Some((
                    DialogPage::OpenWith {
                        mime,
                        store_opt: Some(app),
                        ..
                    },
                    task,
                )) => {
                    let url = format!("mime:///{mime}");
                    if let Some(mut command) =
                        app.command(&[&url]).and_then(|v| v.into_iter().next())
                    {
                        if let Err(err) = spawn_detached(&mut command) {
                            log::warn!("failed to open {:?} with {:?}: {}", url, app.id, err);
                        }
                    } else {
                        log::warn!(
                            "failed to open {:?} with {:?}: failed to get command",
                            url,
                            app.id
                        );
                    }
                    return task;
                }
                Some((dialog_page, task)) => {
                    log::warn!("tried to open with browse from the wrong dialog");
                    return Task::batch([task, self.dialog_pages.push_front(dialog_page)]);
                }
                None => {}
            },
            Message::OpenWithDialog(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if !item.state.selected {
                            continue;
                        }
                        let Some(path) = item.path_opt() else {
                            continue;
                        };
                        let page = self.open_with_page(path.clone(), item.mime.clone());
                        return Task::batch([
                            self.push_dialog(page, Some(CONFIRM_OPEN_WITH_BUTTON_ID.clone())),
                            widget::text_input::focus(self.dialog_text_input.clone()),
                        ]);
                    }
                }
            }
            Message::OpenWithAlways(value) => {
                if let Some(DialogPage::OpenWith { always, .. }) = self.dialog_pages.front_mut() {
                    *always = value;
                }
            }
            Message::OpenWithSelection(index) => {
                if let Some(DialogPage::OpenWith { selected, .. }) = self.dialog_pages.front_mut() {
                    *selected = index;
                }
            }
            Message::OpenWithSearchClear => {
                if let Some(DialogPage::OpenWith {
                    search_app_name, ..
                }) = self.dialog_pages.front_mut()
                {
                    *search_app_name = String::new();
                }
            }
            Message::Paste(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(path) = tab.location.path_opt()
                {
                    let to = path.clone();

                    // Use cached clipboard data if available (needed for Wayland popups)
                    match &self.clipboard_cache {
                        ClipboardCache::Files(contents) => {
                            if contents.paths.is_empty() {
                                return iced::Task::future(tokio::time::sleep(
                                    std::time::Duration::from_millis(300),
                                ))
                                .discard()
                                .chain(
                                    clipboard::read_data::<ClipboardPaste>().map(
                                        move |contents_opt| match contents_opt {
                                            Some(contents) => cosmic::action::app(
                                                Message::PasteContents(to.clone(), contents),
                                            ),
                                            None => {
                                                cosmic::action::app(Message::PasteImage(to.clone()))
                                            }
                                        },
                                    ),
                                );
                            }
                            return self
                                .update(Message::PasteContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Image(contents) => {
                            return self
                                .update(Message::PasteImageContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Video(contents) => {
                            return self
                                .update(Message::PasteVideoContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Text(contents) => {
                            return self
                                .update(Message::PasteTextContents(to.clone(), contents.clone()));
                        }
                        ClipboardCache::Empty => {
                            // Cache is empty, try reading from clipboard directly
                            // (works when triggered from main window, e.g., Ctrl+V)
                            return clipboard::read_data::<ClipboardPaste>().map(
                                move |contents_opt| match contents_opt {
                                    Some(contents) => cosmic::action::app(Message::PasteContents(
                                        to.clone(),
                                        contents,
                                    )),
                                    None => cosmic::action::app(Message::PasteImage(to.clone())),
                                },
                            );
                        }
                    }
                }
            }
            Message::PasteContents(to, mut contents) => {
                // Check the whole selection, including a folder pasted into itself: the move
                // refuses it before anything changes.
                if let ClipboardKind::Cut { is_dnd } = contents.kind
                    && overlapping_move(&contents.paths, &to, is_dnd).is_some()
                {
                    return self.operation(Operation::Move {
                        paths: contents.paths,
                        to,
                        cross_device_copy: is_dnd,
                        verify: self.config.verify_copies,
                    });
                }
                contents.paths.retain(|p| *p != to);
                if into_itself(&contents.paths, &to) {
                    log::warn!("not putting {:?} into itself at {to:?}", contents.paths);
                    return self
                        .toasts
                        .push(widget::toaster::Toast::new(fl!("into-itself")))
                        .map(cosmic::Action::App);
                }
                if !contents.paths.is_empty() {
                    return match contents.kind {
                        ClipboardKind::Copy => self.operation(Operation::Copy {
                            paths: contents.paths,
                            to,
                            verify: self.config.verify_copies,
                        }),
                        ClipboardKind::Cut { is_dnd } => self.operation(Operation::Move {
                            paths: contents.paths,
                            to,
                            cross_device_copy: is_dnd,
                            verify: self.config.verify_copies,
                        }),
                    };
                }
            }
            Message::PasteImage(to) => {
                return clipboard::read_data::<ClipboardPasteImage>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteImageContents(to.clone(), contents))
                        }
                        // No image data in clipboard, try video data
                        None => cosmic::action::app(Message::PasteVideo(to.clone())),
                    }
                });
            }
            Message::PasteImageContents(to, contents) => {
                let Some(extension) = contents.extension() else {
                    log::warn!(
                        "Ignoring paste: unknown image MIME type {:?}",
                        contents.mime_type
                    );
                    return Task::none();
                };

                // Generate unique filename for the pasted image
                let base_name = format!("{}.{}", fl!("pasted-image"), extension);
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted image saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted image: {}", err);
                    }
                }
            }
            Message::PasteVideo(to) => {
                return clipboard::read_data::<ClipboardPasteVideo>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteVideoContents(to.clone(), contents))
                        }
                        // No video data in clipboard, try text data
                        None => cosmic::action::app(Message::PasteText(to.clone())),
                    }
                });
            }
            Message::PasteVideoContents(to, contents) => {
                let Some(extension) = contents.extension() else {
                    log::warn!(
                        "Ignoring paste: unknown video MIME type {:?}",
                        contents.mime_type
                    );
                    return Task::none();
                };

                // Generate unique filename for the pasted video
                let base_name = format!("{}.{}", fl!("pasted-video"), extension);
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted video saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted video: {}", err);
                    }
                }
            }
            Message::PasteText(to) => {
                return clipboard::read_data::<ClipboardPasteText>().map(move |contents_opt| {
                    match contents_opt {
                        Some(contents) => {
                            cosmic::action::app(Message::PasteTextContents(to.clone(), contents))
                        }
                        None => cosmic::action::none(),
                    }
                });
            }
            Message::PasteTextContents(to, contents) => {
                // Generate unique filename for the pasted text
                let base_name = format!("{}.txt", fl!("pasted-text"));
                let base_path = to.join(&base_name);
                let final_path = copy_unique_path(&base_path, &to);

                match fs::write(&final_path, &contents.data) {
                    Ok(_) => {
                        log::info!("Pasted text saved to {:?}", final_path);
                    }
                    Err(err) => {
                        log::error!("Failed to save pasted text: {}", err);
                    }
                }
            }
            Message::CheckClipboard => {
                // Check if clipboard has any paste-able content and cache it
                return clipboard::read_data::<ClipboardPaste>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) if contents.paths.is_empty() => cosmic::action::app(
                            Message::RetryCheckClipboard(ClipboardCache::Files(contents)),
                        ),
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Files(contents),
                        )),
                        _ => cosmic::action::app(Message::CheckClipboardImage),
                    }
                });
            }
            Message::CheckClipboardImage => {
                return clipboard::read_data::<ClipboardPasteImage>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Image(contents),
                        )),
                        None => cosmic::action::app(Message::CheckClipboardVideo),
                    }
                });
            }
            Message::CheckClipboardVideo => {
                return clipboard::read_data::<ClipboardPasteVideo>().map(|contents_opt| {
                    match contents_opt {
                        Some(contents) => cosmic::action::app(Message::ClipboardCached(
                            ClipboardCache::Video(contents),
                        )),
                        None => cosmic::action::app(Message::CheckClipboardText),
                    }
                });
            }
            Message::CheckClipboardText => {
                return clipboard::read_data::<ClipboardPasteText>().map(|contents_opt| {
                    cosmic::action::app(Message::ClipboardCached(match contents_opt {
                        Some(contents) => ClipboardCache::Text(contents),
                        None => ClipboardCache::Empty,
                    }))
                });
            }
            Message::RetryCheckClipboard(cache) => {
                let mut cmds = Vec::new();
                cmds.push(self.update(Message::ClipboardCached(cache)));

                cmds.push(
                    iced::Task::future(tokio::time::sleep(Duration::from_millis(300)))
                        .discard()
                        .chain(
                            clipboard::read_data::<ClipboardPaste>().map(|contents_opt| {
                                match contents_opt {
                                    Some(contents) if !contents.paths.is_empty() => {
                                        cosmic::action::app(Message::ClipboardCached(
                                            ClipboardCache::Files(contents),
                                        ))
                                    }
                                    _ => cosmic::action::app(Message::CheckClipboardImage),
                                }
                            }),
                        ),
                );
                return Task::batch(cmds);
            }
            Message::ClipboardCached(cache) => {
                self.clipboard_cache = cache;
            }
            Message::PendingCancel(id) => {
                self.cancel_operation(id);
            }
            Message::PendingCancelAll => {
                let ids: Vec<_> = self.pending_operations.keys().copied().collect();
                for id in ids {
                    self.cancel_operation(id);
                }
            }
            Message::PendingComplete(id, op_sel) => {
                return self.handle_operation_results(vec![(id, op_sel)], Vec::new());
            }
            Message::PendingDismiss => {
                self.progress_operations.clear();
            }
            Message::PendingError(id, err) => {
                return self.handle_operation_results(Vec::new(), vec![(id, err)]);
            }
            Message::PendingResults(completed, errors) => {
                return self.handle_operation_results(completed, errors);
            }
            Message::PendingPause(id, pause) => {
                if let Some((_, controller)) = self.pending_operations.get(&id) {
                    if pause {
                        controller.pause();
                    } else {
                        controller.unpause();
                    }
                }
                self.update_progress_trackers();
            }
            Message::PendingPauseAll(pause) => {
                for (_, controller) in self.pending_operations.values() {
                    if pause {
                        controller.pause();
                    } else {
                        controller.unpause();
                    }
                }
                self.update_progress_trackers();
            }
            Message::ProgressTick => self.update_progress_trackers(),
            Message::SearchProgressTick => {}
            Message::PermanentlyDelete(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                if !paths.is_empty() {
                    return self.push_dialog(
                        DialogPage::PermanentlyDelete { paths },
                        Some(PERMANENT_DELETE_BUTTON_ID.clone()),
                    );
                }
            }
            Message::Preview(entity_opt) => match self.mode {
                Mode::App => {
                    let show_details = !self.config.show_details;
                    self.context_page = ContextPage::Preview(None, PreviewKind::Selected);
                    self.core.window.show_context = show_details;
                    return cosmic::task::message(Message::SetShowDetails(show_details));
                }
                Mode::Desktop => {
                    let preview_kind = {
                        let mut selected_paths = self.selected_paths(entity_opt);
                        match (selected_paths.next(), selected_paths.next()) {
                            (Some(_), Some(_)) => Some(PreviewKind::Selected),
                            (Some(path), None) => Some(PreviewKind::Location(Location::Path(path))),
                            _ => None,
                        }
                    };

                    if let Some(preview_kind) = preview_kind {
                        let mut settings = window::Settings {
                            decorations: true,
                            min_size: Some(Size::new(360.0, 180.0)),
                            resizable: true,
                            size: Size::new(480.0, 600.0),
                            transparent: true,
                            ..Default::default()
                        };

                        #[cfg(target_os = "linux")]
                        {
                            settings.platform_specific.application_id =
                                crate::dialog::DIALOG_APP_ID.into();
                        }

                        let (id, command) = window::open(settings);
                        self.windows.insert(
                            id,
                            Window::new(WindowKind::Preview(entity_opt, preview_kind)),
                        );
                        return command.map(|_id| cosmic::action::none());
                    }
                }
            },
            Message::RemoveFromRecents(entity_opt) => {
                let paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.operation(Operation::RemoveFromRecents { paths });
            }
            Message::ReloadMimeAppCache => {
                self.mime_app_cache.reload();
            }
            Message::RescanRecents => {
                return self.rescan_recents();
            }
            Message::RescanTrash => {
                return Task::batch([
                    self.refresh_trash_state(),
                    self.rescan_trash(),
                    self.update_desktop(),
                ]);
            }
            Message::TrashStateLoaded { request, result } => match result {
                Ok(is_empty) if request > self.trash_state_last_success => {
                    self.trash_state_last_success = request;
                    self.trash_is_empty = is_empty;
                    let trash = self.nav_model.iter().find(|&entity| {
                        self.nav_model.data::<Location>(entity) == Some(&Location::Trash)
                    });
                    if let Some(entity) = trash {
                        self.nav_model.icon_set(
                            entity,
                            icon::from_name(self.trash_icon_name()).size(16).icon(),
                        );
                    }
                }
                Err(err) => log::warn!("failed to refresh trash state: {err}"),
                Ok(_) => {}
            },
            Message::Rename(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    let selected: Box<[_]> = items
                        .iter()
                        .filter_map(|item| {
                            if item.state.selected {
                                item.path_opt().cloned()
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !selected.is_empty() {
                        let mut last_name = String::new();
                        let tasks: Vec<_> = selected
                            .into_iter()
                            .filter_map(|path| {
                                let parent = path.parent()?.to_path_buf();
                                let name = path.file_name()?.to_str()?.to_string();
                                let dir = path.is_dir();
                                last_name = name.clone();
                                Some(self.dialog_pages.push_back(DialogPage::RenameItem {
                                    from: path,
                                    parent,
                                    name,
                                    dir,
                                }))
                            })
                            .collect();
                        let tasks = tasks.into_iter().chain([
                            widget::text_input::focus(self.dialog_text_input.clone()),
                            widget::text_input::select_until_last(
                                self.dialog_text_input.clone(),
                                &last_name,
                                '.',
                            ),
                        ]);
                        return Task::batch(tasks);
                    }
                }
            }
            Message::ReplaceResult(replace_result) => {
                if let Some((dialog_page, task)) = self.dialog_pages.pop_front() {
                    match dialog_page {
                        DialogPage::Replace { tx, .. } => {
                            return Task::future(async move {
                                let _ = tx.send(replace_result).await;
                                cosmic::action::none()
                            });
                        }
                        other => {
                            log::warn!("tried to send replace result to the wrong dialog");
                            return Task::batch([task, self.dialog_pages.push_front(other)]);
                        }
                    }
                }
            }
            Message::RestoreFromTrash(entity_opt) => {
                let mut trash_items = Vec::new();
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                    && let Some(items) = tab.items_opt()
                {
                    for item in items {
                        if item.state.selected {
                            if let ItemMetadata::Trash { entry, .. } = &item.metadata {
                                trash_items.push(entry.clone());
                            } else {
                                //TODO: error on trying to restore non-trash file?
                            }
                        }
                    }
                }
                if !trash_items.is_empty() {
                    return self.operation(Operation::Restore { items: trash_items });
                }
            }
            Message::ScrollTab(entity, scroll_speed) => {
                // The pane under the pointer scrolls, focused or not; a closed one stops
                if !self.tab_model.contains_item(entity) {
                    self.auto_scroll = None;
                    return Task::none();
                }
                return self.update(Message::TabMessage(
                    Some(entity),
                    tab::Message::ScrollTab(f32::from(scroll_speed) / 10.0),
                ));
            }
            Message::SearchActivate => {
                let mut tasks = vec![];

                if self.search_get().is_none() {
                    tasks.push(self.search_set_active(Some(String::new())));
                } else {
                    tasks.push(widget::text_input::focus(self.search_id.clone()));
                };

                return Task::batch(tasks);
            }
            Message::SearchClear => {
                return self.search_set_active(None);
            }
            Message::SaveSearch(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(Location::Search(scope, query, ..)) =
                    self.tab_model.data::<Tab>(entity).map(|tab| &tab.location)
                    && !query.trim().is_empty()
                {
                    let search = SavedSearch {
                        name: query.trim().to_string(),
                        scope: scope.clone(),
                        query: query.clone(),
                    };
                    return self.push_name_dialog(DialogPage::SaveSearch {
                        search,
                        replace: None,
                    });
                }
            }
            Message::SearchInput(input) => {
                return self.search_set_active(Some(input));
            }
            Message::SetShowDetails(show_details) => {
                config_set!(show_details, show_details);
                return self.update_config();
            }
            Message::SetShowRecents(show_recents) => {
                config_set!(show_recents, show_recents);
                return self.update_config();
            }
            Message::SetTypeToSearch(type_to_search) => {
                config_set!(type_to_search, type_to_search);
                return self.update_config();
            }
            Message::SetSearchContents(search_contents) => {
                config_set!(search_contents, search_contents);
                return self.update_config();
            }
            Message::SetUseDesktopIndex(use_desktop_index) => {
                config_set!(use_desktop_index, use_desktop_index);
                return self.update_config();
            }
            Message::SetSearchMemory(megabytes) => {
                config_set!(search_memory_mb, megabytes);
                return self.update_config();
            }
            Message::SetVerifyCopies(verify_copies) => {
                config_set!(verify_copies, verify_copies);
                return self.update_config();
            }
            Message::SystemThemeModeChange => {
                return self.update_config();
            }
            Message::SplitCompare => {
                let split = self
                    .tab_model
                    .edit_split(|split| split.compare = !split.compare);
                if split.is_some_and(|split| !split.compare) {
                    return self.stop_split_comparison();
                }
            }
            Message::SplitCompareContents => return self.split_compare_contents(),
            Message::SplitContentsCompared(id, pair, verdict) => {
                if let Some(run) = &mut self.content_run
                    && run.id == id
                {
                    run.done += 1;
                    if let Some(differs) = verdict {
                        self.content_verdicts.insert(pair, differs);
                    }
                }
            }
            Message::SplitContentsDone(id) => {
                if self.content_run.as_ref().is_some_and(|run| run.id == id) {
                    return self.stop_content_compare();
                }
            }
            Message::SplitSelectChanged => self.split_select_changed(),
            Message::SplitSyncPreview => return self.split_sync_preview(),
            Message::SplitFocus(entity) => return self.split_focus(entity),
            Message::SplitFocusOther => {
                if let Some(split) = self.split_panes() {
                    return self.split_focus(split.other());
                }
            }
            Message::SplitOpenOpposite(entity_opt) => {
                return self.split_open_opposite(entity_opt);
            }
            Message::SplitSwap => return self.split_swap(),
            Message::SplitToggle => return self.split_toggle(),
            Message::TabActivate(entity) => {
                let mut tasks = vec![];

                self.tab_model.activate(entity);
                self.split_sync();
                if let Some(split) = self.split_panes() {
                    tasks.push(self.restore_scroll(split.other()));
                }
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    {
                        //Restore scroll
                        //TODO: why do scrollers with different IDs get the same scroll position?
                        let scroll = tab.scroll_opt.unwrap_or_default();
                        tasks.push(scrollable::scroll_to(
                            tab.scrollable_id.clone(),
                            AbsoluteOffset {
                                x: Some(scroll.x),
                                y: Some(scroll.y),
                            },
                        ));
                    }
                    self.activate_nav_model_location(&tab.location.clone());
                }
                tasks.push(self.update_title());
                return Task::batch(tasks);
            }
            Message::TabNext => {
                if let Some(entity) = self.tab_model.neighbor(1) {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabPrev => {
                if let Some(entity) = self.tab_model.neighbor(-1) {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabClose(entity_opt) => {
                let mut tasks = Vec::with_capacity(2);

                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let split = self.tab_model.split_of(entity);

                if let Some(split) = split {
                    // Closing a pane leaves the other one alone in its tab
                    if self.tab_model.is_active(entity)
                        && let Some(remaining) =
                            split.panes.into_iter().find(|pane| *pane != entity)
                    {
                        self.tab_model.activate(remaining);
                    }
                } else if self.tab_model.bar().len() == 1 {
                    // If the last tab is closed, close the window
                    tasks.push(Task::future(async move {
                        cosmic::action::app(Message::WindowClose)
                    }));
                } else if self.tab_model.is_active(entity) {
                    // Otherwise, activate closest item
                    let first = self.tab_model.position(entity) == Some(0);
                    if let Some(closest) = self.tab_model.neighbor(if first { 1 } else { -1 }) {
                        self.tab_model.activate(closest);
                    }
                }

                self.tab_model.remove(entity);
                if split.is_some() {
                    tasks.push(self.stop_split_comparison());
                }
                tasks.push(self.update(Message::TabActivate(self.tab_model.active())));
                tasks.push(self.update_watcher());

                return Task::batch(tasks);
            }
            Message::TabCloseAllPanes(entity) => {
                let mut tasks = Vec::with_capacity(2);
                let mut last = entity;
                if let Some(split) = self.tab_model.split_of(entity) {
                    last = split.panes[split.focused];
                    tasks.push(self.update(Message::TabClose(Some(split.other()))));
                }
                tasks.push(self.update(Message::TabClose(Some(last))));
                return Task::batch(tasks);
            }
            Message::TabConfig(config) => {
                if config != self.config.tab {
                    config_set!(tab, config);
                    return self.update_config();
                }
            }
            Message::ToggleColumn(column) => {
                let mut config = self.config.tab;
                config.columns.toggle(column);
                return self.update(Message::TabConfig(config));
            }
            Message::ToggleExactSizes => {
                let mut config = self.config.tab;
                config.exact_sizes = !config.exact_sizes;
                return self.update(Message::TabConfig(config));
            }
            Message::ToggleFoldersFirst => {
                let mut config = self.config.tab;
                config.folders_first = !config.folders_first;
                return self.update(Message::TabConfig(config));
            }
            Message::ToggleShowHidden => {
                let mut config = self.config.tab;
                config.show_hidden = !config.show_hidden;
                return self.update(Message::TabConfig(config));
            }
            Message::TabMessage(entity_opt, tab_message) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                // The context menu opens on right-button release, so refresh paste availability now
                let right_click = matches!(tab_message, tab::Message::RightClick(..));
                // The context menu is about to offer the templates. libcosmic panics if the menu
                // bar's items change while its popup, which then has the focus, is still open.
                if (right_click || matches!(tab_message, tab::Message::RightClickBackground))
                    && self.core.focus_chain().len() <= 1
                {
                    self.templates.refresh();
                }

                let counting_details = matches!(tab_message, tab::Message::CalculateDirSizes(_));
                let tab_commands = match self.tab_model.data_mut::<Tab>(entity) {
                    Some(tab) => tab.update(tab_message, self.modifiers),
                    _ => Vec::new(),
                };

                let mut commands = Vec::new();
                if counting_details {
                    commands.push(self.update_watcher());
                }
                if right_click {
                    commands.push(self.update(Message::CheckClipboard));
                }
                for tab_command in tab_commands {
                    match tab_command {
                        tab::Command::Action(action) => {
                            commands.push(self.update(action.message(Some(entity))));
                        }
                        tab::Command::AddNetworkDrive => {
                            self.context_page = ContextPage::NetworkDrive;
                            self.set_show_context(true);
                        }
                        tab::Command::AddToSidebar(path) => {
                            let mut favorites = self.config.favorites.clone();
                            let favorite = Favorite::from_path(path);
                            let favorite_path = favorite.path_opt();
                            if !favorites.iter().any(|f| f.path_opt() == favorite_path) {
                                favorites.push(favorite);
                            }
                            config_set!(favorites, favorites);
                            commands.push(self.update_config());
                        }
                        tab::Command::AutoScroll(scroll_speed) => {
                            // converting an f32 to an i16 here by multiplying by 10 and casting to i16
                            // further resolution isn't necessary
                            if let Some(scroll_speed_float) = scroll_speed {
                                self.auto_scroll =
                                    Some((entity, (scroll_speed_float * 10.0) as i16));
                            } else if self.auto_scroll.is_some_and(|(e, _)| e == entity) {
                                // Leaving one pane's edge does not stop the other pane
                                self.auto_scroll = None;
                            }
                        }
                        tab::Command::ChangeLocation(tab_title, tab_path, selection_paths) => {
                            // The sidebar follows the focused tab, not the other pane
                            if self.tab_model.is_active(entity) {
                                self.activate_nav_model_location(&tab_path);
                            }

                            self.tab_model.text_set(entity, tab_title);
                            self.type_select_prefix.clear();
                            commands.push(Task::batch([
                                self.update_title(),
                                self.update_watcher(),
                                self.update_tab(entity, tab_path, selection_paths),
                            ]));
                        }
                        tab::Command::Surface(action) => {
                            // re-type the tab's surface action the way its messages are re-typed
                            let action = action
                                .map(move |message| Message::TabMessage(Some(entity), message));
                            commands.push(self.update(Message::Surface(action)));
                        }
                        tab::Command::Delete(paths) => commands.push(self.delete(paths)),
                        tab::Command::DropFiles(to, from) => {
                            commands.push(self.update(Message::PasteContents(to, from)));
                        }
                        tab::Command::ClearRecents => {
                            match recently_used_xbel::clear_recently_used() {
                                Ok(()) => {}
                                Err(err) => {
                                    log::warn!("failed to clear recents history: {}", err);
                                }
                            }
                        }
                        tab::Command::EmptyTrash => {
                            return self.push_dialog(
                                DialogPage::EmptyTrash,
                                Some(EMPTY_TRASH_BUTTON_ID.clone()),
                            );
                        }
                        #[cfg(feature = "desktop")]
                        tab::Command::ExecEntryAction(entry, action) => {
                            Self::exec_entry_action(&entry, action);
                        }
                        tab::Command::RunContextAction(action) => {
                            let paths: Box<[_]> = self.selected_paths(Some(entity)).collect();
                            if let Some(preset) = self.config.context_actions.get(action) {
                                if preset.confirm {
                                    commands.push(self.push_dialog(
                                        DialogPage::RunContextAction { action, paths },
                                        Some(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                                    ));
                                } else {
                                    context_action::run(
                                        &self.config.context_actions,
                                        action,
                                        &paths,
                                    );
                                }
                            } else {
                                log::warn!("invalid context action index `{action}`");
                            }
                        }
                        tab::Command::Iced(iced_command) => {
                            commands.push(iced_command.0.map(move |x| {
                                cosmic::action::app(Message::TabMessage(Some(entity), x))
                            }));
                        }
                        tab::Command::OpenFile(paths) => commands.push(self.open_file(&paths)),
                        tab::Command::OpenInNewTab(path) => {
                            commands.push(self.open_tab(Location::Path(path), false, None));
                        }
                        tab::Command::OpenInNewWindow(path) => match env::current_exe() {
                            Ok(exe) => match process::Command::new(&exe).arg(path).spawn() {
                                Ok(_child) => {}
                                Err(err) => {
                                    log::error!("failed to execute {}: {}", exe.display(), err);
                                }
                            },
                            Err(err) => {
                                log::error!("failed to get current executable path: {err}");
                            }
                        },
                        tab::Command::OpenTrash => {
                            let mut command = process::Command::new("astrofarer");
                            command.arg("--trash");
                            match spawn_detached(&mut command) {
                                Ok(()) => {}
                                Err(err) => {
                                    log::warn!("failed to run astrofarer --trash: {err}");
                                }
                            }
                        }
                        tab::Command::Preview(kind) => {
                            self.context_page = ContextPage::Preview(Some(entity), kind);
                            self.set_show_context(true);
                        }
                        tab::Command::SetOpenWith(mime, id) => {
                            //TODO: this will block for a few ms, run in background?
                            self.mime_app_cache.set_default(mime, id);
                        }
                        tab::Command::SetPermissions(path, mode) => {
                            commands.push(self.operation(Operation::SetPermissions { path, mode }));
                        }
                        tab::Command::SetMultiplePermissions(permissions) => {
                            commands.push(
                                self.join_operations(
                                    permissions
                                        .into_iter()
                                        .map(|(path, mode)| Operation::SetPermissions {
                                            path,
                                            mode,
                                        })
                                        .collect(),
                                ),
                            );
                        }
                        tab::Command::SetColumns(columns) => {
                            let mut config = self.config.tab;
                            config.columns = columns;
                            commands.push(self.update(Message::TabConfig(config)));
                        }
                        tab::Command::WindowDrag => {
                            if let Some(window_id) = self.core.main_window_id() {
                                commands.push(window::drag(window_id));
                            }
                        }
                        tab::Command::WindowToggleMaximize => {
                            if let Some(window_id) = self.core.main_window_id() {
                                commands.push(window::toggle_maximize(window_id));
                            }
                        }
                        tab::Command::SetGroupBy(location, group_by) => {
                            self.state.remember_group_by(
                                self.state_handler.as_ref(),
                                location.clone(),
                                group_by,
                                self.config.tab.group_by,
                            );
                            // Choosing the default makes the tab follow it again
                            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                                let choice = self.state.group_by.get(&location).copied();
                                tab.set_group_by_choice(choice);
                            }
                        }
                        tab::Command::SetSort(location, heading_options, direction) => {
                            let default_sort = tab::SORT_OPTION_FALLBACK
                                .get(&location)
                                .copied()
                                .unwrap_or((HeadingOptions::Name, true));
                            let changed = if default_sort == (heading_options, direction) {
                                self.state.sort_names.remove(&location).is_some()
                            } else {
                                // force reordering of inserted values so new settings are not dropped in the truncation step
                                _ = self.state.sort_names.remove(&location);
                                _ = self
                                    .state
                                    .sort_names
                                    .insert(location, (heading_options, direction))
                                    .is_none_or(|old| old != (heading_options, direction));

                                const MAX_SORT_NAMES: usize = 999;
                                if self.state.sort_names.len() > MAX_SORT_NAMES {
                                    // truncate is not a good fit because it drops the items at the end, which are newest...
                                    self.state.sort_names = self
                                        .state
                                        .sort_names
                                        .split_off(self.state.sort_names.len() - MAX_SORT_NAMES);
                                }

                                true
                            };

                            if !self.must_save_sort_names & changed {
                                self.must_save_sort_names = true;
                                return cosmic::Task::future(async move {
                                    tokio::time::sleep(Duration::from_secs(1)).await;
                                    cosmic::action::app(Message::SaveSortNames)
                                });
                            }
                        }
                    }
                }
                return Task::batch(commands);
            }
            Message::TabNew => {
                let active = self.tab_model.active();
                let location = match self.tab_model.data::<Tab>(active) {
                    Some(tab) => tab.location.clone(),
                    None => Location::Path(home_dir()),
                };
                return self.open_tab(location, true, None);
            }
            Message::TabRescan(entity, mut location, parent_item_opt, items, selection_paths) => {
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    let searches = location.is_same_search_scope(&tab.location);
                    if !searches && location != tab.location {
                        location = location.normalize();
                        tab.location = tab.location.normalize();
                    }
                    if searches || location == tab.location {
                        tab.parent_item_opt = parent_item_opt;
                        let location_str = location.to_string();
                        // Before the items, which are checked against the grouping
                        tab.set_group_by_choice(self.state.group_by.get(&location_str).copied());
                        // A search lists its results itself, and may have begun to
                        if !searches {
                            tab.set_items(items);
                        }
                        let sort = self
                            .state
                            .sort_names
                            .get(&location_str)
                            .or_else(|| SORT_OPTION_FALLBACK.get(&location_str))
                            .unwrap_or(&(HeadingOptions::Name, true));

                        tab.sort_name = sort.0;
                        tab.sort_direction = sort.1;

                        let mut tasks = Vec::with_capacity(2);

                        if let Some(selection_paths) = selection_paths {
                            tab.select_paths(selection_paths);

                            // Ensure selected path is scrolled to after redraw
                            tasks.push(Task::done(cosmic::action::app(Message::TabMessage(
                                Some(entity),
                                tab::Message::ScrollToFocused,
                            ))));
                        }

                        tasks.push(clipboard::read_data::<ClipboardPaste>().map(|p| {
                            cosmic::action::app(Message::CutPaths(match p {
                                Some(s) => match s.kind {
                                    ClipboardKind::Copy => Vec::new(),
                                    ClipboardKind::Cut { .. } => s.paths,
                                },
                                None => Vec::new(),
                            }))
                        }));

                        tasks.push(self.update_watcher());
                        return Task::batch(tasks);
                    }
                }
            }
            Message::TabView(entity_opt, view) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    if matches!(tab.mode, tab::Mode::Desktop) {
                        return Task::none();
                    }

                    tab.set_view(view);
                }
                let mut config = self.config.tab;
                config.view = view;
                return self.update(Message::TabConfig(config));
            }
            Message::CutPaths(paths) => {
                if let Some(tab) = self.tab_model.active_data_mut::<Tab>() {
                    tab.refresh_cut(&paths);
                }
            }
            Message::TimeConfigChange(time_config) => {
                self.config.tab.military_time = time_config.military_time;
                return self.update_config();
            }
            Message::ToggleContextPage(context_page) => {
                //TODO: ensure context menus are closed
                if self.context_page == context_page
                    || matches!(self.context_page, ContextPage::Preview(_, _))
                {
                    self.set_show_context(!self.core.window.show_context);
                } else {
                    self.set_show_context(true);
                }
                self.context_page = context_page;
                // Preview status is preserved across restarts
                if matches!(self.context_page, ContextPage::Preview(_, _)) {
                    return cosmic::task::message(cosmic::action::app(Message::SetShowDetails(
                        self.core.window.show_context,
                    )));
                }
            }
            Message::Undo(_id) => {}
            Message::UndoTrash(id, recently_trashed) => {
                self.toasts.remove(id);

                let mut paths = Vec::with_capacity(recently_trashed.len());
                let icon_sizes = self.config.tab.icon_sizes;

                return cosmic::task::future(async move {
                    match tokio::task::spawn_blocking(move || Location::Trash.scan(icon_sizes))
                        .await
                    {
                        Ok((_parent_item_opt, items)) => {
                            for path in &*recently_trashed {
                                for item in &items {
                                    if let ItemMetadata::Trash { ref entry, .. } = item.metadata
                                        && &entry.original_path == path
                                    {
                                        paths.push(entry.clone());
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            log::warn!("failed to rescan: {err}");
                        }
                    }

                    Message::UndoTrashStart(paths)
                });
            }
            Message::UndoTrashStart(items) => {
                return self.operation(Operation::Restore { items });
            }
            Message::WindowClose => {
                if let Some(window_id) = self.core.main_window_id() {
                    self.core.set_main_window_id(None);
                    return Task::batch([
                        window::close(window_id),
                        Task::future(async move { cosmic::action::app(Message::MaybeExit) }),
                    ]);
                }
            }
            Message::WindowCloseRequested(id) => {
                self.remove_window(&id);
            }
            Message::WindowMaximize(id, maximized) => {
                return window::maximize(id, maximized);
            }
            Message::WindowNew => match env::current_exe() {
                Ok(exe) => {
                    let mut command = process::Command::new(&exe);

                    // make the new window open at the same location as the currently active tab by
                    // passing respective command line arguments
                    let entity = self.tab_model.active();
                    let active_tab_location =
                        self.tab_model.data::<Tab>(entity).map(|tab| &tab.location);
                    match active_tab_location {
                        Some(
                            Location::Desktop(path, ..)
                            | Location::Path(path)
                            | Location::Search(SearchLocation::Path(path), ..),
                        ) => {
                            command.arg(path);
                        }
                        Some(Location::Network(uri, ..)) => {
                            command.arg(uri);
                        }
                        Some(Location::Recents | Location::Search(SearchLocation::Recents, ..)) => {
                            command.arg("--recents");
                        }
                        Some(Location::Trash | Location::Search(SearchLocation::Trash, ..)) => {
                            command.arg("--trash");
                        }
                        None => {}
                    };

                    match command.spawn() {
                        Ok(_child) => {}
                        Err(err) => {
                            log::error!("failed to execute {}: {}", exe.display(), err);
                        }
                    }
                }
                Err(err) => {
                    log::error!("failed to get current executable path: {err}");
                }
            },
            Message::ZoomDefault(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_to_default(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::ZoomIn(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_in_view(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::ZoomOut(entity_opt) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let mut config = self.config.tab;
                if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                    zoom_out_view(tab.config.view, &mut config.icon_sizes);
                }
                return self.update(Message::TabConfig(config));
            }
            Message::DndEnterNav(entity) => {
                if let Some(location) = self.nav_model.data::<Location>(entity) {
                    self.nav_dnd_hover = Some((location.clone(), Instant::now()));
                    let location = location.clone();
                    return Task::perform(tokio::time::sleep(HOVER_DURATION), move |()| {
                        cosmic::Action::App(Message::DndHoverLocTimeout(location.clone()))
                    });
                }
            }
            Message::DndExitNav => {
                self.nav_dnd_hover = None;
            }
            Message::DndDropNav(entity, data, action) => {
                self.nav_dnd_hover = None;
                if let Some((location, data)) = self.nav_model.data::<Location>(entity).zip(data) {
                    let kind = match action {
                        DndAction::Move => ClipboardKind::Cut { is_dnd: true },
                        _ => ClipboardKind::Copy,
                    };
                    let ret = match location {
                        Location::Path(p) => self.update(Message::PasteContents(
                            p.clone(),
                            ClipboardPaste {
                                kind,
                                paths: data.paths,
                            },
                        )),
                        Location::Trash if matches!(action, DndAction::Move) => {
                            self.delete(data.paths)
                        }
                        _ => {
                            log::warn!("Copy to trash is not supported.");
                            Task::none()
                        }
                    };
                    return ret;
                }
            }
            Message::DndHoverLocTimeout(location) => {
                if self
                    .nav_dnd_hover
                    .as_ref()
                    .is_some_and(|(loc, i)| *loc == location && i.elapsed() >= HOVER_DURATION)
                {
                    self.nav_dnd_hover = None;
                    let entity = self.tab_model.active();
                    let title_opt = match self.tab_model.data_mut::<Tab>(entity) {
                        Some(tab) => {
                            tab.change_location(&location, None);
                            Some(tab.title())
                        }
                        None => None,
                    };
                    if let Some(title) = title_opt {
                        self.tab_model.text_set(entity, title);
                        return Task::batch([
                            self.update_title(),
                            self.update_watcher(),
                            self.update_tab(entity, location, None),
                        ]);
                    }
                }
            }
            Message::DndEnterTab(entity, mimes) => {
                if mimes.iter().all(|m| m.as_str() != "x-astrofarer/tab-dnd") {
                    self.tab_dnd_hover = Some((entity, Instant::now()));
                    return Task::perform(tokio::time::sleep(HOVER_DURATION), move |()| {
                        cosmic::Action::App(Message::DndHoverTabTimeout(entity))
                    });
                }
            }
            Message::DndExitTab => {
                // Files only passing over a tab must not switch to it once they are elsewhere
                self.tab_dnd_hover = None;
            }
            Message::DndDropTab(entity, data, action) => {
                self.tab_dnd_hover = None;
                if let Some((tab, data)) = self.tab_model.data::<Tab>(entity).zip(data) {
                    let kind = match action {
                        DndAction::Move => ClipboardKind::Cut { is_dnd: true },
                        _ => ClipboardKind::Copy,
                    };
                    let ret = match &tab.location {
                        Location::Trash if matches!(action, DndAction::Move) => {
                            self.delete(data.paths)
                        }
                        _ => {
                            if let Some(path) = tab.location.path_opt() {
                                self.update(Message::PasteContents(
                                    path.clone(),
                                    ClipboardPaste {
                                        kind,
                                        paths: data.paths,
                                    },
                                ))
                            } else {
                                log::warn!("{:?} to {:?} is not supported.", action, tab.location);
                                Task::none()
                            }
                        }
                    };
                    return ret;
                }
            }
            Message::DndHoverTabTimeout(entity) => {
                if self
                    .tab_dnd_hover
                    .as_ref()
                    .is_some_and(|(e, i)| *e == entity && i.elapsed() >= HOVER_DURATION)
                {
                    self.tab_dnd_hover = None;
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::NavBarClose(entity) => {
                if let Some(data) = self.nav_model.data::<MounterData>(entity)
                    && let Some(mounter) = MOUNTERS.get(&data.0)
                {
                    return mounter
                        .unmount(data.1.clone())
                        .map(|()| cosmic::action::none());
                }
            }
            Message::NavBarContext(entity) => {
                self.nav_bar_context_id = entity;

                let tab_entity = self.tab_model.active();
                if let Some(tab) = self.tab_model.data_mut::<Tab>(tab_entity) {
                    tab.edit_location = None;
                }
            }
            Message::NavFavoriteMove(entity, change) => {
                self.move_nav_favorite(entity, change);
            }
            Message::NavFolderDrop(slot, paths) => {
                self.nav_dnd_hover = None;
                return self.insert_favorites(slot, &paths);
            }
            Message::NavMenuAction(action) => match action {
                NavMenuAction::AddToSidebar(entity) => {
                    if let Some(favorite) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(|location| self.config.new_network_favorite(location))
                    {
                        let mut favorites = self.config.favorites.clone();
                        favorites.push(favorite);
                        config_set!(favorites, favorites);
                        return self.update_config();
                    }
                }
                NavMenuAction::ClearRecents => match recently_used_xbel::clear_recently_used() {
                    Ok(()) => {}
                    Err(err) => {
                        log::warn!("failed to clear recents history: {}", err);
                    }
                },
                NavMenuAction::EmptyTrash => {
                    return self
                        .push_dialog(DialogPage::EmptyTrash, Some(EMPTY_TRASH_BUTTON_ID.clone()));
                }
                NavMenuAction::Open(entity) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        return self.open_file(&[path]);
                    }
                }
                NavMenuAction::OpenWith(entity) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        match item_from_path(&path, IconSizes::default()) {
                            Ok(item) => {
                                let page = self.open_with_page(path, item.mime);
                                return self.push_dialog(page, None);
                            }
                            Err(err) => {
                                log::warn!(
                                    "failed to get item for path {}: {}",
                                    path.display(),
                                    err
                                );
                            }
                        }
                    }
                }
                NavMenuAction::RunContextAction(entity, action) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                        .cloned()
                    {
                        let paths = vec![path];
                        if let Some(preset) = self.config.context_actions.get(action) {
                            if preset.confirm {
                                return self.push_dialog(
                                    DialogPage::RunContextAction {
                                        action,
                                        paths: paths.into_boxed_slice(),
                                    },
                                    Some(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                                );
                            }
                            context_action::run(&self.config.context_actions, action, &paths);
                        } else {
                            log::warn!("invalid context action index `{action}`");
                        }
                    }
                }
                NavMenuAction::OpenInNewTab(entity) => {
                    if let Some(location) = self.nav_location(entity) {
                        return self.open_tab(location, false, None);
                    }
                }
                NavMenuAction::OpenInSplitView(entity) => {
                    if let Some(location) = self.nav_location(entity) {
                        return self.split_open_beside(self.tab_model.active(), location);
                    }
                }

                NavMenuAction::OpenInNewWindow(entity) => 'open_in_new_window: {
                    if let Some(location) = self.nav_model.data::<Location>(entity) {
                        match env::current_exe() {
                            Ok(exe) => {
                                let mut command = process::Command::new(&exe);
                                match location {
                                    Location::Path(path) => {
                                        command.arg(path);
                                    }
                                    Location::Trash => {
                                        command.arg("--trash");
                                    }
                                    Location::Network(uri, _, Some(_)) => {
                                        command.arg(uri);
                                    }
                                    Location::Network(..) => {
                                        command.arg("--network");
                                    }
                                    Location::Recents => {
                                        command.arg("--recents");
                                    }
                                    _ => {
                                        log::error!(
                                            "unsupported location for open in new window: {location:?}"
                                        );
                                        break 'open_in_new_window;
                                    }
                                }
                                match command.spawn() {
                                    Ok(_child) => {}
                                    Err(err) => {
                                        log::error!("failed to execute {}: {}", exe.display(), err);
                                    }
                                }
                            }
                            Err(err) => {
                                log::error!("failed to get current executable path: {err}");
                            }
                        }
                    }
                }

                NavMenuAction::MoveUp(entity) => {
                    self.move_nav_favorite(entity, FavoriteMove::Up);
                }

                NavMenuAction::MoveDown(entity) => {
                    self.move_nav_favorite(entity, FavoriteMove::Down);
                }

                NavMenuAction::Preview(entity) => {
                    if let Some(path) = self
                        .nav_model
                        .data::<Location>(entity)
                        .and_then(Location::path_opt)
                    {
                        match item_from_path(path, IconSizes::default()) {
                            Ok(item) => {
                                self.context_page = ContextPage::Preview(
                                    None,
                                    PreviewKind::Custom(PreviewItem(Box::new(item))),
                                );
                                self.set_show_context(true);
                            }
                            Err(err) => {
                                log::warn!(
                                    "failed to get item from path {}: {}",
                                    path.display(),
                                    err
                                );
                            }
                        }
                    }
                }

                NavMenuAction::RemoveFromSidebar(entity) => {
                    // Only the sidebar entry goes; the files it found are not touched
                    if let Some(SavedSearchIndex(search_i)) =
                        self.nav_model.data::<SavedSearchIndex>(entity)
                    {
                        let mut saved_searches = self.config.saved_searches.clone();
                        if *search_i < saved_searches.len() {
                            saved_searches.remove(*search_i);
                            config_set!(saved_searches, saved_searches);
                            return self.update_config();
                        }
                    }
                    if let Some(FavoriteIndex(favorite_i)) =
                        self.nav_model.data::<FavoriteIndex>(entity)
                    {
                        let mut favorites = self.config.favorites.clone();
                        favorites.remove(*favorite_i);
                        config_set!(favorites, favorites);
                        return self.update_config();
                    }
                }

                NavMenuAction::ChangeSidebarLabel(entity) => {
                    if let Some(search) = self.nav_saved_search(entity) {
                        let page = DialogPage::SaveSearch {
                            search: search.clone(),
                            replace: Some(search),
                        };
                        return self.push_name_dialog(page);
                    }
                    if let Some(favorite) = self.nav_model.data::<FavoriteIndex>(entity).and_then(
                        |FavoriteIndex(favorite_i)| self.config.favorites.get(*favorite_i),
                    ) {
                        let favorite = favorite.clone();
                        let label = favorite.display_name().unwrap_or_else(|| fl!("filesystem"));
                        return Task::batch([
                            self.dialog_pages
                                .push_back(DialogPage::ChangeSidebarLabel { favorite, label }),
                            widget::text_input::focus(self.dialog_text_input.clone()),
                            widget::text_input::select_all(self.dialog_text_input.clone()),
                        ]);
                    }
                }
            },
            Message::Recents => {
                if self.config.show_recents {
                    return self.open_tab(Location::Recents, false, None);
                }
            }
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::OutputEvent(output_event, output) => match output_event {
                OutputEvent::Created(output_info_opt) => {
                    let output_id = output.id();
                    log::info!("output {output_id}: created");

                    let surface_id = WindowId::unique();
                    if let Some(old_surface_id) =
                        self.surface_ids.insert(output.clone(), surface_id)
                    {
                        log::warn!("output {output_id}: already had surface ID {old_surface_id:?}");
                    }

                    let display = match output_info_opt {
                        Some(output_info) => match output_info.name {
                            Some(output_name) => {
                                self.surface_names.insert(surface_id, output_name.clone());
                                output_name
                            }
                            None => {
                                log::warn!("output {output_id}: no output name");
                                String::new()
                            }
                        },
                        None => {
                            log::warn!("output {output_id}: no output info");
                            String::new()
                        }
                    };

                    let (entity, command) = self.open_tab_entity(
                        Location::Desktop(crate::desktop_dir(), display, self.config.desktop),
                        false,
                        None,
                        widget::Id::unique(),
                        Some(surface_id),
                    );
                    self.windows
                        .insert(surface_id, Window::new(WindowKind::Desktop(entity)));
                    return Task::batch([
                        command,
                        cosmic::task::message(cosmic::Action::Surface(
                            cosmic::surface::action::app_layer_shell(
                                |_| Default::default(),
                                move |_: &mut App| SctkLayerSurfaceSettings {
                                    id: surface_id,
                                    layer: Layer::Bottom,
                                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                                    input_zone: None,
                                    anchor: Anchor::TOP
                                        | Anchor::BOTTOM
                                        | Anchor::LEFT
                                        | Anchor::RIGHT,
                                    output: IcedOutput::Output(output.clone()),
                                    namespace: "astrofarer-applet".into(),
                                    size: Some((None, None)),
                                    margin: IcedMargin {
                                        top: 0,
                                        bottom: 0,
                                        left: 0,
                                        right: 0,
                                    },
                                    exclusive_zone: 0,
                                    size_limits: Limits::NONE.min_width(1.0).min_height(1.0),
                                },
                                None,
                            ),
                        )),
                        #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                        overlap_notify(surface_id, true),
                    ]);
                }
                OutputEvent::Removed => {
                    log::info!("output {}: removed", output.id());
                    match self.surface_ids.remove(&output) {
                        Some(surface_id) => {
                            self.remove_window(&surface_id);
                            self.surface_names.remove(&surface_id);
                            return destroy_layer_surface(surface_id);
                        }
                        None => {
                            log::warn!("output {}: no surface found", output.id());
                        }
                    }
                }
                OutputEvent::InfoUpdate(_output_info) => {
                    log::info!("output {}: info update", output.id());
                }
            },
            Message::Cosmic(cosmic) => {
                return Task::perform(async move { cosmic }, cosmic::action::cosmic);
            }
            Message::None => {}
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::Overlap(w_id, overlap_notify_event) => match overlap_notify_event {
                OverlapNotifyEvent::OverlapLayerAdd {
                    identifier,
                    namespace,
                    logical_rect,
                    exclusive,
                    ..
                } => {
                    if exclusive > 0 || namespace == "Dock" || namespace == "Panel" {
                        self.overlap.insert(identifier, (w_id, logical_rect));
                        self.handle_overlap();
                    }
                }
                OverlapNotifyEvent::OverlapLayerRemove { identifier } => {
                    self.overlap.remove(&identifier);
                    self.handle_overlap();
                }
                _ => {}
            },
            Message::Size(window_id, size) => {
                if self.core.main_window_id() == Some(window_id) {
                    self.size = Some(size);
                } else {
                    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                    self.layer_sizes.insert(window_id, size);
                }
            }
            Message::Eject => {
                #[cfg(feature = "gvfs")]
                {
                    let mut paths = self.selected_paths(None);
                    if let Some(p) = paths.next() {
                        {
                            for (k, mounter_items) in &self.mounter_items {
                                if let Some(mounter) = MOUNTERS.get(k)
                                    && let Some(item) = mounter_items
                                        .iter()
                                        .find(|&item| item.path().is_some_and(|path| path == p))
                                {
                                    return mounter
                                        .unmount(item.clone())
                                        .map(|()| cosmic::action::none());
                                }
                            }
                        }
                    }
                }
            }
            Message::Focused(id) => {
                // A menu popup gains the focus too, and libcosmic panics if the menu bar's items
                // change while it is open
                if self.core.main_window_id() == Some(id) || self.windows.contains_key(&id) {
                    self.templates.refresh();
                }
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                if let Some(w) = self.windows.get(&id)
                    && let WindowKind::Desktop(entity) = &w.kind
                {
                    self.tab_model.activate(*entity);
                }
                // Check clipboard when window gains focus
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                return self.update(Message::CheckClipboard);
                // HACK: Wait a moment for the data to be available.
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                return cosmic::task::future(async {
                    _ = tokio::time::sleep(Duration::from_millis(300)).await;
                    cosmic::action::app(Message::CheckClipboard)
                });
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
            Message::SaveSortNames => {
                self.must_save_sort_names = false;
                if let Some(state_handler) = self.state_handler.as_ref()
                    && let Err(err) = state_handler
                        .set::<&FxOrderMap<String, (HeadingOptions, bool)>>(
                            "sort_names",
                            &self.state.sort_names,
                        )
                {
                    log::warn!("Failed to save sort names: {err:?}");
                }
            }
            Message::NetworkDriveOpenEntityAfterMount { entity } => {
                return self.on_nav_select(entity);
            }
            Message::NetworkDriveOpenTabAfterMount { location } => {
                return self.open_tab(location, false, None);
            }
            Message::ReorderTab(event) => {
                if let Some(entity) = self.tab_model.reorder(event) {
                    return self.update(Message::TabActivate(entity));
                }
            }
        }

        Task::none()
    }

    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Message>> {
        if !self.core.window.show_context {
            return None;
        }

        Some(match &self.context_page {
            ContextPage::About => context_drawer::about(
                &self.about,
                |url| Message::LaunchUrl(url.to_string()),
                Message::ToggleContextPage(ContextPage::About),
            ),
            ContextPage::EditHistory => context_drawer::context_drawer(
                self.edit_history(),
                Message::ToggleContextPage(ContextPage::EditHistory),
            )
            .title(fl!("edit-history")),
            ContextPage::NetworkDrive => {
                let mut text_input =
                    widget::text_input(fl!("enter-server-address"), &self.network_drive_input);
                let button = if self.network_drive_connecting.is_some() {
                    widget::button::standard(fl!("connecting"))
                } else {
                    text_input = text_input
                        .on_input(Message::NetworkDriveInput)
                        .on_submit(|_| Message::NetworkDriveSubmit);
                    widget::button::standard(fl!("connect")).on_press(Message::NetworkDriveSubmit)
                };
                context_drawer::context_drawer(
                    self.network_drive(),
                    Message::ToggleContextPage(ContextPage::NetworkDrive),
                )
                .title(fl!("add-network-drive"))
                .header(text_input)
                .footer(widget::row::with_children([
                    widget::space::horizontal().into(),
                    button.into(),
                ]))
            }
            ContextPage::Preview(entity_opt, kind) => {
                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());
                let actions = self
                    .tab_model
                    .data::<Tab>(entity)
                    .and_then(|tab| {
                        let mut selected =
                            tab.items_opt()?.iter().filter(|item| item.state.selected);

                        match (selected.next(), selected.next()) {
                            // Exactly one item
                            (Some(item), None) => Some(
                                item.preview_actions()
                                    .map(move |x| Message::TabMessage(Some(entity), x)),
                            ),
                            // Zero or more than one item
                            _ => None,
                        }
                    })
                    .unwrap_or_else(|| widget::space::horizontal().into());
                context_drawer::context_drawer(
                    self.preview(entity_opt, kind, true)
                        .map(move |x| Message::TabMessage(Some(entity), x)),
                    Message::ToggleContextPage(ContextPage::Preview(Some(entity), kind.clone())),
                )
                .actions(actions)
            }
            ContextPage::Settings => context_drawer::context_drawer(
                self.settings(),
                Message::ToggleContextPage(ContextPage::Settings),
            )
            .title(fl!("settings")),
        })
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        let entity = self.tab_model.active();
        if let Some(tab) = self.tab_model.data::<Tab>(entity)
            && tab.gallery
        {
            return Some(
                tab.gallery_view()
                    .map(move |x| Message::TabMessage(Some(entity), x)),
            );
        }
        let dialog_page = self.dialog_pages.front()?;

        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();

        let dialog = match dialog_page {
            DialogPage::Compress {
                paths,
                to,
                name,
                archive_type,
                level,
                threads,
                password,
                confirm,
            } => {
                let mut dialog = widget::dialog().title(fl!("create-archive"));

                let name_check = NameCheck::of(to, name, archive_type.extension(), None);
                if let Some(note) = name_check.note(name) {
                    dialog = dialog.tertiary_action(widget::text::body(note));
                }
                let complete_maybe = name_check
                    .allows_the_name()
                    .then_some(Message::DialogComplete);
                // A mistyped password would lock the files away, so it is caught here
                let complete_maybe = if complete_maybe.is_some()
                    && passwords_differ(*archive_type, password, confirm)
                {
                    dialog =
                        dialog.tertiary_action(widget::text::body(fl!("passwords-do-not-match")));
                    None
                } else {
                    complete_maybe
                };

                let archive_types = ArchiveType::all();
                let selected = archive_types.iter().position(|&x| x == *archive_type);
                dialog = dialog
                    .primary_action(
                        widget::button::suggested(fl!("create"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("file-name")).into(),
                            widget::row::with_children([
                                widget::text_input("", name.as_str())
                                    .id(self.dialog_text_input.clone())
                                    .on_input(move |name| {
                                        Message::DialogUpdate(DialogPage::Compress {
                                            paths: paths.clone(),
                                            to: to.clone(),
                                            name,
                                            archive_type: *archive_type,
                                            level: *level,
                                            threads: *threads,
                                            password: password.clone(),
                                            confirm: confirm.clone(),
                                        })
                                    })
                                    .on_submit_maybe(
                                        complete_maybe.clone().map(|maybe| move |_| maybe.clone()),
                                    )
                                    .into(),
                                Element::from(widget::dropdown(
                                    archive_types,
                                    selected,
                                    move |index| index,
                                ))
                                .map(|index| {
                                    Message::DialogUpdate(DialogPage::Compress {
                                        paths: paths.clone(),
                                        to: to.clone(),
                                        name: name.clone(),
                                        archive_type: archive_types[index],
                                        level: *level,
                                        threads: *threads,
                                        password: password.clone(),
                                        confirm: confirm.clone(),
                                    })
                                }),
                            ])
                            .align_y(Alignment::Center)
                            .spacing(space_xxs)
                            .into(),
                        ])
                        .spacing(space_xxs),
                    );

                if archive_type.has_levels() {
                    let levels = CompressionLevel::ALL;
                    dialog = dialog.control(widget::column::with_children([
                        widget::text::body(fl!("compression-level")).into(),
                        Element::from(widget::dropdown(
                            levels.map(CompressionLevel::label).to_vec(),
                            levels.iter().position(|x| x == level),
                            move |index| index,
                        ))
                        .map(move |index| {
                            Message::DialogUpdate(DialogPage::Compress {
                                paths: paths.clone(),
                                to: to.clone(),
                                name: name.clone(),
                                archive_type: *archive_type,
                                level: levels[index],
                                threads: *threads,
                                password: password.clone(),
                                confirm: confirm.clone(),
                            })
                        }),
                    ]));
                }

                if archive_type.has_threads() {
                    let choices = CompressionThreads::choices();
                    let labels: Vec<String> = choices.iter().map(|x| x.get().to_string()).collect();
                    let selected = choices.iter().position(|x| x == threads);
                    dialog = dialog.control(widget::column::with_children([
                        widget::text::body(fl!("compression-threads")).into(),
                        Element::from(widget::dropdown(labels, selected, move |index| index)).map(
                            move |index| {
                                Message::DialogUpdate(DialogPage::Compress {
                                    paths: paths.clone(),
                                    to: to.clone(),
                                    name: name.clone(),
                                    archive_type: *archive_type,
                                    level: *level,
                                    threads: choices[index],
                                    password: password.clone(),
                                    confirm: confirm.clone(),
                                })
                            },
                        ),
                    ]));
                }

                if *archive_type == ArchiveType::Zip {
                    let update = move |password: Password, confirm: Password| {
                        Message::DialogUpdate(DialogPage::Compress {
                            paths: paths.clone(),
                            to: to.clone(),
                            name: name.clone(),
                            archive_type: *archive_type,
                            level: *level,
                            threads: *threads,
                            password,
                            confirm,
                        })
                    };
                    let submit = complete_maybe.map(|maybe| move |_| maybe.clone());
                    dialog = dialog.control(
                        widget::column::with_children([
                            widget::text::body(fl!("password")).into(),
                            widget::text_input("", password.0.as_str())
                                .password()
                                .on_input(move |typed| update(Password(typed), confirm.clone()))
                                .on_submit_maybe(submit.clone())
                                .into(),
                            widget::text::body(fl!("confirm-password")).into(),
                            widget::text_input("", confirm.0.as_str())
                                .password()
                                .on_input(move |typed| update(password.clone(), Password(typed)))
                                .on_submit_maybe(submit)
                                .into(),
                            widget::text::caption(fl!("zip-encryption")).into(),
                        ])
                        .spacing(space_xxs),
                    );
                }

                dialog
            }
            DialogPage::EmptyTrash => widget::dialog()
                .title(fl!("empty-trash-title"))
                .body(fl!("empty-trash-warning"))
                .primary_action(
                    widget::button::suggested(fl!("empty-trash"))
                        .on_press(Message::DialogComplete)
                        .id(EMPTY_TRASH_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::FailedOperation(id) => {
                let (operation, _, err) = self.failed_operations.get(id)?;

                widget::dialog()
                    .title(fl!("failed-operation"))
                    .body(operation.failed_message(err))
                    .icon(icon::from_name("dialog-error").size(64))
                    //TODO: retry action
                    .primary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::FailedOperations(ids) => {
                let errors: Vec<String> = ids
                    .iter()
                    .filter_map(|id| match self.failed_operations.get(id) {
                        Some((operation, _, err)) => Some(operation.failed_message(err)),
                        _ => None,
                    })
                    .collect();

                widget::dialog()
                    .title(fl!("failed-operations"))
                    .body(errors.join("\n\n"))
                    .icon(icon::from_name("dialog-error").size(64))
                    //TODO: retry action
                    .primary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::TestResults(ids) => {
                let results = ids
                    .iter()
                    .filter_map(|id| self.archive_tests.get(id))
                    .map(|test| widget::text::body(test.text()).into());
                let list = widget::column::with_children(results.collect::<Vec<_>>())
                    .spacing(space_s)
                    .width(Length::Fill);

                widget::dialog()
                    .title(fl!("test-results"))
                    .control(widget::container(widget::scrollable(list)).max_height(320.0))
                    .primary_action(
                        widget::button::suggested(fl!("test-close"))
                            .on_press(Message::DialogCancel),
                    )
            }
            DialogPage::ExtractPassword { id, password } => {
                let (operation, _) = self.waiting_for_password.get(id)?;
                let path = match operation {
                    Operation::Extract {
                        paths, progress, ..
                    } => &paths[progress.next_archive],
                    Operation::Verify { path, .. } => path,
                    _ => unreachable!(),
                };
                widget::dialog()
                    .title(fl!("extract-password-required"))
                    .body(fl!(
                        "extract-password-archive",
                        name = path.to_string_lossy()
                    ))
                    .icon(icon::from_name("dialog-error").size(64))
                    .control(
                        widget::text_input("", &password.0)
                            .password()
                            .on_input(move |password| {
                                Message::DialogUpdate(DialogPage::ExtractPassword {
                                    id: *id,
                                    password: Password(password),
                                })
                            })
                            .on_submit(|_| Message::DialogComplete)
                            .id(self.dialog_text_input.clone()),
                    )
                    .primary_action(
                        widget::button::suggested(match operation {
                            Operation::Verify { .. } => fl!("verify-archive"),
                            _ => fl!("extract-here"),
                        })
                        .on_press(Message::DialogComplete),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::MountError {
                mounter_key: _,
                item: _,
                error,
            } => widget::dialog()
                .title(fl!("mount-error"))
                .body(error)
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::standard(fl!("try-again"))
                        .on_press(Message::DialogComplete)
                        .id(MOUNT_ERROR_TRY_AGAIN_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::NetworkAuth {
                mounter_key,
                uri,
                auth,
                auth_tx,
            } => {
                let mut controls = widget::column::with_capacity(4);
                let mut id_assigned = false;

                if let Some(username) = &auth.username_opt {
                    let mut input = widget::text_input(fl!("username"), username)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    username_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                        id_assigned = true;
                    }
                    controls = controls.push(input);
                }

                if let Some(domain) = &auth.domain_opt {
                    let mut input = widget::text_input(fl!("domain"), domain)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    domain_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                        id_assigned = true;
                    }
                    controls = controls.push(input);
                }

                if let Some(password) = &auth.password_opt {
                    let mut input = widget::secure_input(fl!("password"), password, None, true)
                        .on_input(move |value| {
                            Message::DialogUpdate(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    password_opt: Some(value),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            })
                        })
                        .on_submit(|_| Message::DialogComplete);
                    if !id_assigned {
                        input = input.id(self.dialog_text_input.clone());
                    }
                    controls = controls.push(input);
                }

                if let Some(remember) = &auth.remember_opt {
                    controls = controls.push(
                        widget::checkbox(*remember)
                            .label(fl!("remember-password"))
                            .on_toggle(move |value| {
                                Message::DialogUpdate(DialogPage::NetworkAuth {
                                    mounter_key: *mounter_key,
                                    uri: uri.clone(),
                                    auth: MounterAuth {
                                        remember_opt: Some(value),
                                        ..auth.clone()
                                    },
                                    auth_tx: auth_tx.clone(),
                                })
                            }),
                    );
                }

                let mut parts = auth.message.splitn(2, '\n');
                let title = parts.next().unwrap_or_default();
                let body = parts.next().unwrap_or_default();

                let mut widget = widget::dialog()
                    .title(title)
                    .body(body)
                    .control(controls.spacing(space_s))
                    .primary_action(
                        widget::button::suggested(fl!("connect")).on_press(Message::DialogComplete),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    );

                if let Some(_anonymous) = &auth.anonymous_opt {
                    widget = widget.tertiary_action(
                        widget::button::text(fl!("connect-anonymously")).on_press(
                            Message::DialogUpdateComplete(DialogPage::NetworkAuth {
                                mounter_key: *mounter_key,
                                uri: uri.clone(),
                                auth: MounterAuth {
                                    anonymous_opt: Some(true),
                                    ..auth.clone()
                                },
                                auth_tx: auth_tx.clone(),
                            }),
                        ),
                    );
                }

                widget
            }
            DialogPage::NetworkError {
                mounter_key: _,
                uri: _,
                error,
            } => widget::dialog()
                .title(fl!("network-drive-error"))
                .body(error)
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::standard(fl!("try-again")).on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
            DialogPage::NewItem { parent, name, dir } => {
                let mut dialog = widget::dialog().title(if *dir {
                    fl!("create-new-folder")
                } else {
                    fl!("create-new-file")
                });

                let name_check = NameCheck::of(parent, name, "", None);
                if let Some(note) = name_check.note(name) {
                    dialog = dialog.tertiary_action(widget::text::body(note));
                }
                let complete_maybe = name_check
                    .allows_the_name()
                    .then_some(Message::DialogComplete);

                dialog
                    .primary_action(
                        widget::button::suggested(fl!("save"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(if *dir {
                                fl!("folder-name")
                            } else {
                                fl!("file-name")
                            })
                            .into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::NewItem {
                                        parent: parent.clone(),
                                        name,
                                        dir: *dir,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::RunContextAction { action, paths } => {
                let name = self
                    .config
                    .context_actions
                    .get(*action)
                    .map_or_else(|| fl!("context-action"), |preset| preset.name.clone());

                widget::dialog()
                    .title(fl!("context-action-confirm-title", name = name))
                    .body(fl!("context-action-confirm-warning", items = paths.len()))
                    .icon(icon::from_name("dialog-error").size(64))
                    .primary_action(
                        widget::button::suggested(fl!("run"))
                            .on_press(Message::DialogComplete)
                            .id(CONFIRM_CONTEXT_ACTION_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::OpenWith {
                path,
                mime,
                selected,
                store_opt,
                search_app_name,
                always,
            } => {
                let mut available_apps = self.mime_app_cache.get_apps_for_mime(mime, true);
                available_apps.retain(|(app, _)| {
                    app.name
                        .to_lowercase()
                        .trim()
                        .contains(search_app_name.to_lowercase().as_str().trim())
                });
                open_with_dialog(
                    path,
                    mime,
                    *selected,
                    store_opt,
                    search_app_name,
                    *always,
                    &available_apps,
                    self.size
                        .map_or(480.0, |size| (size.height - 256.0).min(480.0)),
                    &self.dialog_text_input,
                )
            }
            DialogPage::PermanentlyDelete { paths } => {
                let target = if paths.len() == 1 {
                    format!(
                        "\"{}\"",
                        paths[0].file_name().map_or_else(
                            || paths[0].to_string_lossy(),
                            std::ffi::OsStr::to_string_lossy
                        )
                    )
                } else {
                    fl!("selected-items", items = paths.len())
                };

                widget::dialog()
                    .title(fl!("permanently-delete-question"))
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DialogComplete)
                            .id(PERMANENT_DELETE_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(widget::text(fl!(
                        "permanently-delete-warning",
                        target = target
                    )))
            }
            DialogPage::DeleteTrash { items } => {
                let target = if items.len() == 1 {
                    format!("\"{}\"", items[0].name.to_string_lossy())
                } else {
                    fl!("selected-items", items = items.len())
                };

                widget::dialog()
                    .title(fl!("permanently-delete-question"))
                    .primary_action(
                        widget::button::destructive(fl!("delete"))
                            .on_press(Message::DialogComplete)
                            .id(DELETE_TRASH_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(widget::text(fl!(
                        "permanently-delete-warning",
                        target = target
                    )))
            }
            DialogPage::ChangeSidebarLabel { favorite, label } => {
                let complete_maybe = if label.trim().is_empty() {
                    None
                } else {
                    Some(Message::DialogComplete)
                };

                widget::dialog()
                    .title(fl!("change-sidebar-label"))
                    .primary_action(
                        widget::button::suggested(fl!("save"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("sidebar-label")).into(),
                            widget::text_input("", label.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |label| {
                                    Message::DialogUpdate(DialogPage::ChangeSidebarLabel {
                                        favorite: favorite.clone(),
                                        label,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::SaveSearch { search, replace } => {
                let complete_maybe = if search.name.trim().is_empty() {
                    None
                } else {
                    Some(Message::DialogComplete)
                };

                widget::dialog()
                    .title(if replace.is_some() {
                        fl!("change-sidebar-label")
                    } else {
                        fl!("save-search-title")
                    })
                    .primary_action(
                        widget::button::suggested(fl!("save"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(fl!("sidebar-label")).into(),
                            widget::text_input("", search.name.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::SaveSearch {
                                        search: SavedSearch {
                                            name,
                                            ..search.clone()
                                        },
                                        replace: replace.clone(),
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::RenameItem {
                from,
                parent,
                name,
                dir,
            } => {
                let mut dialog = widget::dialog().title(if *dir {
                    fl!("rename-folder")
                } else {
                    fl!("rename-file")
                });

                let name_check = NameCheck::of(parent, name, "", Some(from));
                if let Some(note) = name_check.note(name) {
                    dialog = dialog.tertiary_action(widget::text::body(note));
                }
                let complete_maybe = name_check
                    .allows_the_name()
                    .then_some(Message::DialogComplete);

                dialog
                    .primary_action(
                        widget::button::suggested(fl!("rename-confirm"))
                            .on_press_maybe(complete_maybe.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
                    .control(
                        widget::column::with_children([
                            widget::text::body(if *dir {
                                fl!("folder-name")
                            } else {
                                fl!("file-name")
                            })
                            .into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .double_click_select_delimiter('.')
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::RenameItem {
                                        from: from.clone(),
                                        parent: parent.clone(),
                                        name,
                                        dir: *dir,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::Replace {
                from,
                to,
                from_link_target,
                to_link_target,
                multiple,
                apply_to_all,
                conflict_count,
                tx,
            } => {
                let military_time = self.config.tab.military_time;
                let dialog = widget::dialog()
                    .title(fl!("replace-title", filename = to.name.as_str()))
                    .body(fl!("replace-warning-operation"))
                    .control(
                        to.replace_view(
                            fl!("original-file"),
                            military_time,
                            to_link_target.as_deref(),
                        )
                        .map(|x| Message::TabMessage(None, x)),
                    )
                    .control(
                        from.replace_view(
                            fl!("replace-with"),
                            military_time,
                            from_link_target.as_deref(),
                        )
                        .map(|x| Message::TabMessage(None, x)),
                    )
                    .primary_action(
                        widget::button::suggested(fl!("replace"))
                            .on_press(Message::ReplaceResult(ReplaceResult::Replace(
                                *apply_to_all,
                            )))
                            .id(REPLACE_BUTTON_ID.clone()),
                    );
                if *multiple {
                    dialog
                        .control(
                            widget::checkbox(*apply_to_all)
                                .label(format!("{} ({})", fl!("apply-to-all"), *conflict_count))
                                .on_toggle(|apply_to_all| {
                                    Message::DialogUpdate(DialogPage::Replace {
                                        from: from.clone(),
                                        to: to.clone(),
                                        from_link_target: from_link_target.clone(),
                                        to_link_target: to_link_target.clone(),
                                        multiple: *multiple,
                                        apply_to_all,
                                        conflict_count: *conflict_count,
                                        tx: tx.clone(),
                                    })
                                }),
                        )
                        .secondary_action(
                            widget::button::standard(fl!("skip")).on_press(Message::ReplaceResult(
                                ReplaceResult::Skip(*apply_to_all),
                            )),
                        )
                        .tertiary_action(
                            widget::row::with_children([
                                widget::button::text(fl!("cancel"))
                                    .on_press(Message::ReplaceResult(ReplaceResult::Cancel))
                                    .into(),
                                widget::button::text(fl!("keep-both"))
                                    .on_press(Message::ReplaceResult(ReplaceResult::KeepBoth(
                                        *apply_to_all,
                                    )))
                                    .into(),
                            ])
                            .spacing(space_xxs),
                        )
                } else {
                    dialog
                        .secondary_action(
                            widget::button::standard(fl!("cancel"))
                                .on_press(Message::ReplaceResult(ReplaceResult::Cancel)),
                        )
                        .tertiary_action(
                            widget::button::text(fl!("keep-both"))
                                .on_press(Message::ReplaceResult(ReplaceResult::KeepBoth(false))),
                        )
                }
            }
            DialogPage::SetExecutableAndLaunch { path } => {
                let name = match path.file_name() {
                    Some(file_name) => file_name.to_str(),
                    None => path.as_os_str().to_str(),
                };
                widget::dialog()
                    .title(fl!("set-executable-and-launch"))
                    .primary_action(
                        widget::button::text(fl!("set-and-launch"))
                            .class(theme::Button::Suggested)
                            .on_press(Message::DialogComplete)
                            .id(SET_EXECUTABLE_AND_LAUNCH_CONFIRM_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::text(fl!("cancel"))
                            .class(theme::Button::Standard)
                            .on_press(Message::DialogCancel),
                    )
                    .control(widget::text::text(fl!(
                        "set-executable-and-launch-description",
                        name = name
                    )))
            }
            DialogPage::CompareContents => {
                let (done, total) = self
                    .content_run
                    .as_ref()
                    .map_or((0, 0), |run| (run.done, run.total));
                widget::dialog()
                    .title(fl!("compare-contents"))
                    .body(fl!("compare-contents-progress", done = done, total = total))
                    .control(
                        widget::determinate_linear(if total == 0 {
                            0.0
                        } else {
                            done as f32 / total as f32
                        })
                        .width(Length::Fill)
                        .girth(Length::Fixed(4.0)),
                    )
                    .primary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::SyncPreview(plan) => {
                let to = plan.to.display().to_string();
                let rows = plan.entries.iter().map(|entry| {
                    let (label, style): (String, fn(&cosmic::Theme) -> _) = match entry.action {
                        compare::SyncAction::New => (fl!("sync-new"), compare::one_sided_text),
                        compare::SyncAction::Replace => (fl!("sync-replace"), compare::size_text),
                        compare::SyncAction::ReplaceNewer => {
                            (fl!("sync-replace-newer"), compare::newer_text)
                        }
                        compare::SyncAction::MissingFolder => {
                            (fl!("sync-missing-folder"), compare::newer_text)
                        }
                        compare::SyncAction::IntoItself => {
                            (fl!("sync-into-itself"), compare::newer_text)
                        }
                        compare::SyncAction::FolderInTheWay => {
                            (fl!("sync-folder-in-the-way"), compare::newer_text)
                        }
                        compare::SyncAction::FileInTheWay => {
                            (fl!("sync-file-in-the-way"), compare::newer_text)
                        }
                    };
                    widget::row::with_children(vec![
                        widget::text::body(entry.relative.display().to_string())
                            .width(Length::Fill)
                            .into(),
                        widget::text::body(label)
                            .class(cosmic::theme::Text::Custom(style))
                            .into(),
                    ])
                    .spacing(space_s)
                    .into()
                });
                let list = widget::column::with_children(rows.collect::<Vec<_>>())
                    .spacing(space_xxs)
                    .width(Length::Fill);
                let copies = plan.copies();
                let mut copy = widget::button::suggested(fl!("copy"));
                if copies > 0 {
                    copy = copy.on_press(Message::DialogComplete);
                }
                widget::dialog()
                    .title(fl!("sync-preview"))
                    .body(format!(
                        "{}\n\n{}",
                        fl!(
                            "sync-preview-direction",
                            count = copies,
                            from = plan.from.display().to_string(),
                            to = to.clone()
                        ),
                        fl!("sync-preview-kept", to = to)
                    ))
                    .control(widget::container(widget::scrollable(list)).max_height(240.0))
                    .primary_action(copy)
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
            DialogPage::FavoritePathError { path, .. } => widget::dialog()
                .title(fl!("favorite-path-error"))
                .body(fl!(
                    "favorite-path-error-description",
                    path = path.as_os_str().to_str()
                ))
                .icon(icon::from_name("dialog-error").size(64))
                .primary_action(
                    widget::button::destructive(fl!("remove"))
                        .on_press(Message::DialogComplete)
                        .id(FAVORITE_PATH_ERROR_REMOVE_BUTTON_ID.clone()),
                )
                .secondary_action(
                    widget::button::standard(fl!("keep")).on_press(Message::DialogCancel),
                ),
        };
        Some(dialog.into())
    }

    fn footer(&self) -> Option<Element<'_, Message>> {
        if self.progress_operations.is_empty() {
            return None;
        }

        let mut title = String::new();
        let mut total_progress = 0.0;
        let mut count = 0;
        let mut all_paused = true;
        let mut rates = Vec::new();
        for (id, (op, controller)) in &self.pending_operations {
            if !controller.is_paused() {
                all_paused = false;
            }
            if op.show_progress_notification() {
                if let Some(tracker) = self.progress_trackers.get(id) {
                    rates.push(tracker.rates());
                }
                let progress = controller.progress();
                if title.is_empty() {
                    title = op.pending_text(progress, controller.status());
                }
                total_progress += progress;
                count += 1;
            }
        }
        let running = count;
        // Adjust the progress bar so it does not jump around when operations finish
        for id in &self.progress_operations {
            if self.complete_operations.contains_key(id) {
                total_progress += 1.0;
                count += 1;
            }
        }
        let finished = count - running;
        total_progress /= count as f32;
        if running >= 1 && (running > 1 || finished > 0) {
            if finished > 0 {
                title = fl!(
                    "operations-running-finished",
                    running = running,
                    finished = finished,
                    percent = ((total_progress * 100.0) as i32)
                );
            } else {
                title = fl!(
                    "operations-running",
                    running = running,
                    percent = ((total_progress * 100.0) as i32)
                );
            }
        }

        let status = combined_status(
            self.pending_operations
                .values()
                .map(|(_, controller)| controller.status()),
        );
        let footer_rates = combined_rate_text(rates, status);

        Some(footer_body(
            title,
            total_progress,
            all_paused,
            running,
            footer_rates,
        ))
    }

    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        vec![menu::menu_bar(
            &self.core,
            self.tab_model.active_data::<Tab>(),
            &self.config,
            &self.modifiers,
            &self.key_binds,
            self.clipboard_has_content(),
            &self.templates,
            self.split_panes().is_some(),
            self.split_panes().is_some_and(|split| split.compare),
        )]
    }

    fn header_end(&self) -> Vec<Element<'_, Self::Message>> {
        let mut elements = Vec::with_capacity(2);

        elements.push(menu::quick_access(
            self.core.main_window_id(),
            self.core.is_condensed(),
            self.tab_model.active_data::<Tab>(),
            &self.key_binds,
            self.split_panes().is_some(),
        ));

        if let Some(term) = self.search_get() {
            if self.core.is_condensed() {
                elements.push(
                    //TODO: selected state is not appearing different
                    widget::button::icon(icon::from_name("system-search-symbolic"))
                        .on_press(Message::SearchClear)
                        .padding(8)
                        .selected(true)
                        .into(),
                );
            } else {
                elements.push(
                    widget::text_input::search_input("", term)
                        .width(Length::Fixed(240.0))
                        .id(self.search_id.clone())
                        .on_clear(Message::SearchClear)
                        .on_input(Message::SearchInput)
                        .into(),
                );
            }
        } else {
            elements.push(
                widget::button::icon(icon::from_name("system-search-symbolic"))
                    .on_press(Message::SearchActivate)
                    .padding(8)
                    .into(),
            );
        }

        elements
    }

    /// Creates a view after each update.
    fn view(&self) -> Element<'_, Self::Message> {
        let cosmic_theme::Spacing {
            space_xxs, space_s, ..
        } = theme::spacing();

        let mut tab_column = widget::column::with_capacity(4);

        if self.core.is_condensed()
            && let Some(term) = self.search_get()
        {
            tab_column = tab_column.push(
                widget::container(
                    widget::text_input::search_input("", term)
                        .width(Length::Fill)
                        .id(self.search_id.clone())
                        .on_clear(Message::SearchClear)
                        .on_input(Message::SearchInput),
                )
                .padding(space_xxs),
            );
        }

        if self.tab_model.bar().len() > 1 {
            let panes = Rc::new(self.tab_model.bar_panes());
            let on_pane = |message: fn(Entity) -> Message| {
                let panes = Rc::clone(&panes);
                move |item| panes.get(&item).copied().map_or(Message::None, message)
            };
            let entered = Rc::clone(&panes);
            let dropped = Rc::clone(&panes);
            tab_column = tab_column.push(
                widget::container(
                    widget::tab_bar::horizontal(self.tab_model.bar())
                        .button_height(32)
                        .button_spacing(space_xxs)
                        .enable_tab_drag(String::from("x-astrofarer/tab-dnd"))
                        .on_reorder(Message::ReorderTab)
                        .tab_drag_threshold(25.)
                        .on_activate(on_pane(Message::TabActivate))
                        .on_close(on_pane(Message::TabCloseAllPanes))
                        .on_dnd_enter(move |item, mimes| {
                            entered
                                .get(&item)
                                .map_or(Message::None, |pane| Message::DndEnterTab(*pane, mimes))
                        })
                        .on_dnd_leave(|_| Message::DndExitTab)
                        .on_dnd_drop(move |item, data, action| {
                            dropped.get(&item).map_or(Message::DndExitTab, |pane| {
                                Message::DndDropTab(*pane, data, action)
                            })
                        })
                        .drag_id(self.tab_drag_id),
                )
                .width(Length::Fill)
                .padding([0, space_s]),
            );
        }

        if let Some(split) = self.split_panes() {
            tab_column = tab_column.push(self.split_view(split));
        } else {
            let entity = self.tab_model.active();
            if let Some(tab) = self.tab_model.data::<Tab>(entity) {
                let tab_view = tab
                    .view(
                        &self.key_binds,
                        &self.modifiers,
                        self.clipboard_has_content(),
                        &self.config.context_actions,
                        &self.templates,
                    )
                    .map(move |message| Message::TabMessage(Some(entity), message));
                tab_column = tab_column.push(tab_view);
            }
        }

        // The toaster is added on top of an empty element to ensure that it does not override context menus
        tab_column = tab_column.push(widget::toaster(&self.toasts, widget::space::horizontal()));

        let content: Element<_> = tab_column.into();

        content
    }

    fn view_window(&self, id: WindowId) -> Element<'_, Self::Message> {
        let content = match self.windows.get(&id) {
            Some(window) => match &window.kind {
                WindowKind::Desktop(entity) => {
                    let mut tab_column = widget::column::with_capacity(3);

                    let tab_view = match self.tab_model.data::<Tab>(*entity) {
                        Some(tab) => tab
                            .view(
                                &self.key_binds,
                                &window.modifiers,
                                self.clipboard_has_content(),
                                &self.config.context_actions,
                                &self.templates,
                            )
                            .map(move |message| Message::TabMessage(Some(*entity), message)),
                        None => widget::space::vertical().into(),
                    };

                    tab_column = tab_column.push(tab_view);

                    // The toaster is added on top of an empty element to ensure that it does not override context menus
                    tab_column =
                        tab_column.push(widget::toaster(&self.toasts, widget::space::horizontal()));
                    return if let Some(margin) = self.margin.get(&id) {
                        if margin.0 >= 0. || margin.2 >= 0. {
                            tab_column = widget::column::with_children([
                                space::vertical().height(margin.0).into(),
                                tab_column.into(),
                                space::vertical().height(margin.2).into(),
                            ]);
                        }
                        if margin.1 >= 0. || margin.3 >= 0. {
                            Element::from(widget::row::with_children([
                                space::horizontal().width(margin.1).into(),
                                tab_column.into(),
                                space::horizontal().width(margin.3).into(),
                            ]))
                        } else {
                            tab_column.into()
                        }
                    } else {
                        tab_column.into()
                    };
                }
                WindowKind::DesktopViewOptions => self.desktop_view_options(),
                WindowKind::Dialogs(id) => match self.dialog() {
                    Some(element) => return widget::autosize::autosize(element, id.clone()).into(),
                    None => widget::space::horizontal().into(),
                },
                WindowKind::Preview(entity_opt, kind) => self
                    .preview(entity_opt, kind, false)
                    .map(|x| Message::TabMessage(*entity_opt, x)),
                WindowKind::FileDialog(..) => match &self.file_dialog_opt {
                    Some(dialog) => return dialog.view(id),
                    None => widget::text("Unknown window ID").into(),
                },
            },
            None => {
                return self.view_main().map(|message| match message {
                    cosmic::Action::App(app) => app,
                    cosmic::Action::Cosmic(cosmic) => Message::Cosmic(cosmic),
                    cosmic::Action::Surface(action) => Message::Surface(action),
                    cosmic::Action::None => Message::None,
                });
            }
        };

        widget::container(widget::id_container(
            widget::scrollable(content),
            widget::Id::new("main container for files"),
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .class(theme::Container::WindowBackground)
        .into()
    }

    fn system_theme_update(
        &mut self,
        _keys: &[&'static str],
        _new_theme: &cosmic::cosmic_theme::Theme,
    ) -> Task<Self::Message> {
        self.update(Message::SystemThemeModeChange)
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        struct WatcherSubscription;
        struct TimeSubscription;
        #[cfg(all(
            not(feature = "desktop-applet"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        struct RecentsWatcherSubscription;

        let mut subscriptions = vec![
            event::listen_with(|event, status, window_id| match event {
                Event::Mouse(mouse::Event::ButtonPressed(button)) => match status {
                    event::Status::Ignored => Some(Message::Mouse(window_id, button)),
                    event::Status::Captured => None,
                },
                Event::Keyboard(KeyEvent::KeyPressed {
                    key,
                    physical_key,
                    modifiers,
                    text,
                    ..
                }) => match status {
                    event::Status::Ignored => {
                        Some(Message::Key(window_id, modifiers, key, physical_key, text))
                    }
                    event::Status::Captured => None,
                },
                Event::Keyboard(KeyEvent::ModifiersChanged(modifiers)) => {
                    Some(Message::ModifiersChanged(window_id, modifiers))
                }
                Event::Window(WindowEvent::Focused) => Some(Message::Focused(window_id)),
                Event::Window(WindowEvent::CloseRequested) => Some(Message::WindowClose),
                Event::Window(WindowEvent::Opened { position: _, size }) => {
                    Some(Message::Size(window_id, size))
                }
                Event::Window(WindowEvent::Resized(s)) => Some(Message::Size(window_id, s)),
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                Event::PlatformSpecific(event::PlatformSpecific::Wayland(wayland_event)) => {
                    match wayland_event {
                        WaylandEvent::Output(output_event, output) => {
                            Some(Message::OutputEvent(output_event, output))
                        }
                        #[cfg(feature = "desktop")]
                        WaylandEvent::OverlapNotify(event, ..) => {
                            Some(Message::Overlap(window_id, event))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }),
            Config::subscription().map(|update| {
                if !update.errors.is_empty() {
                    log::info!(
                        "errors loading config {:?}: {:?}",
                        update.keys,
                        update.errors
                    );
                }
                Message::Config(update.config)
            }),
            cosmic_config::config_subscription::<_, TimeConfig>(
                TypeId::of::<TimeSubscription>(),
                TIME_CONFIG_ID.into(),
                1,
            )
            .map(|update| {
                if !update.errors.is_empty() {
                    log::info!(
                        "errors loading time config {:?}: {:?}",
                        update.keys,
                        update.errors
                    );
                }
                Message::TimeConfigChange(update.config)
            }),
            Subscription::run_with(TypeId::of::<WatcherSubscription>(), |_| {
                stream::channel(
                    100,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        let watcher_res = {
                            let mut output = output.clone();
                            new_debouncer(
                                time::Duration::from_millis(250),
                                Some(time::Duration::from_millis(250)),
                                move |events_res: notify_debouncer_full::DebounceEventResult| {
                                    match events_res {
                                        Ok(mut events) => {
                                            log::debug!("{events:?}");

                                            events.retain(|event| {
                                            match &event.kind {
                                                notify::EventKind::Access(_) => {
                                                    // Data not mutated
                                                    false
                                                }
                                                notify::EventKind::Modify(
                                                    notify::event::ModifyKind::Metadata(e),
                                                ) if (*e != notify::event::MetadataKind::Any
                                                    && *e
                                                        != notify::event::MetadataKind::WriteTime) =>
                                                {
                                                    // Data not mutated nor modify time changed
                                                    false
                                                }
                                                _ => true
                                            }
                                        });

                                            if !events.is_empty() {
                                                match futures::executor::block_on(async {
                                                    output.send(Message::NotifyEvents(events)).await
                                                }) {
                                                    Ok(()) => {}
                                                    Err(err) => {
                                                        log::warn!(
                                                            "failed to send notify events: {err:?}"
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            log::warn!("failed to watch files: {err:?}");
                                        }
                                    }
                                },
                            )
                        };

                        match watcher_res {
                            Ok(watcher) => {
                                match output
                                    .send(Message::NotifyWatcher(WatcherWrapper {
                                        watcher_opt: Some(watcher),
                                    }))
                                    .await
                                {
                                    Ok(()) => {}
                                    Err(err) => {
                                        log::warn!("failed to send notify watcher: {err:?}");
                                    }
                                }
                            }
                            Err(err) => {
                                log::warn!("failed to create file watcher: {err:?}");
                            }
                        }

                        std::future::pending().await
                    },
                )
            }),
            #[cfg(feature = "desktop")]
            Subscription::run(|| {
                stream::channel(
                    1,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        mime_app::watch(move || {
                            futures::executor::block_on(async {
                                _ = output.send(Message::ReloadMimeAppCache).await;
                            })
                        })
                        .await;

                        std::future::pending().await
                    },
                )
            }),
            #[cfg(all(
                not(feature = "desktop-applet"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            Subscription::run_with(TypeId::of::<RecentsWatcherSubscription>(), |_| {
                stream::channel(
                    1,
                    |mut output: futures::channel::mpsc::Sender<Message>| async move {
                        let Some(recents_path) = recently_used_xbel::dir() else {
                            log::warn!(
                                "failed to watch recents changes: .recently_used.xbel does not exist"
                            );
                            return std::future::pending().await;
                        };

                        let watcher_res = new_debouncer(
                            time::Duration::from_millis(250),
                            Some(time::Duration::from_millis(250)),
                            move |event_res: notify_debouncer_full::DebounceEventResult| {
                                match event_res {
                                    Ok(events) => {
                                        // Programs differ in how they modify the recents file so the
                                        // rescan is triggered on any event but access.
                                        if events.iter().any(|event| {
                                            let kind = event.kind;
                                            kind.is_create()
                                                || kind.is_modify()
                                                || kind.is_remove()
                                                || kind.is_other()
                                        }) && let Err(e) = futures::executor::block_on(async {
                                            output.send(Message::RescanRecents).await
                                        }) {
                                            log::warn!(
                                                "open recents tabs need to be updated but sending message failed: {e:?}"
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "failed to watch recents file for changes: {e:?}"
                                        )
                                    }
                                }
                            },
                        );

                        match watcher_res {
                            Ok(mut watcher) => {
                                if let Err(e) = watcher
                                    .watch(&recents_path, notify::RecursiveMode::NonRecursive)
                                {
                                    log::warn!(
                                        "failed to add recents file `{}` to watcher: {}",
                                        recents_path.display(),
                                        e
                                    );
                                }

                                // Don't drop the watcher.
                                std::future::pending::<()>().await;
                            }
                            Err(e) => {
                                log::warn!("failed to create new watcher for recents file: {e:?}")
                            }
                        }

                        std::future::pending().await
                    },
                )
            }),
        ];

        if let Some(auto_scroll) = self.auto_scroll {
            subscriptions.push(
                iced::time::every(time::Duration::from_millis(10))
                    .with(auto_scroll)
                    .map(|((entity, scroll_speed), _)| Message::ScrollTab(entity, scroll_speed)),
            );
        }

        subscriptions.extend(MOUNTERS.iter().map(|(key, mounter)| {
            mounter
                .subscription()
                .with(*key)
                .map(|(key, mounter_message)| match mounter_message {
                    MounterMessage::Items(items) => Message::MounterItems(key, items),
                    MounterMessage::MountResult(item, res) => Message::MountResult(key, item, res),
                    MounterMessage::NetworkAuth(uri, auth, auth_tx) => {
                        Message::NetworkAuth(key, uri, auth, auth_tx)
                    }
                    MounterMessage::NetworkResult(uri, res) => {
                        Message::NetworkResult(key, uri, res)
                    }
                })
        }));
        // Keep Trash notifications independent of the chooser's mount subscription.
        subscriptions.extend(
            MOUNTERS
                .iter()
                .map(|(key, mounter)| Self::trash_subscription(*key, mounter.trash_changes())),
        );

        // Searches count in their own threads; redraw the panel to show how far they got.
        if self.core.window.show_context
            && matches!(self.context_page, ContextPage::EditHistory)
            && !self.search_activities().is_empty()
        {
            subscriptions.push(
                cosmic::iced::time::every(Duration::from_millis(500))
                    .map(|_| Message::SearchProgressTick),
            );
        }

        if !self.pending_operations.is_empty() {
            if self.core.main_window_id().is_some() {
                // Force refresh the UI every 100ms while an operation is active.
                if self.progress_is_changing() {
                    subscriptions.push(
                        cosmic::iced::time::every(Duration::from_millis(100))
                            .map(|_| Message::ProgressTick),
                    );
                }
            } else {
                // Handle notification when window is closed and operations are in progress
                #[cfg(feature = "notify")]
                {
                    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
                    struct NotificationSubscription;
                    subscriptions.push(Subscription::run_with(
                        TypeId::of::<NotificationSubscription>(),
                        |_| {
                            stream::channel(
                                1,
                                move |mut msg_tx: futures::channel::mpsc::Sender<_>| async move {
                                    tokio::task::spawn_blocking(move || {
                                        match notify_rust::Notification::new()
                                            .summary(&fl!("notification-in-progress"))
                                            .timeout(notify_rust::Timeout::Never)
                                            .show()
                                        {
                                            Ok(notification) => {
                                                let _ = futures::executor::block_on(async {
                                                    msg_tx
                                                        .send(Message::Notification(Arc::new(
                                                            std::sync::Mutex::new(notification),
                                                        )))
                                                        .await
                                                });
                                            }
                                            Err(err) => {
                                                log::warn!("failed to create notification: {err}");
                                            }
                                        }
                                    })
                                    .await
                                    .unwrap();

                                    std::future::pending().await
                                },
                            )
                        },
                    ));
                }
            }
        }

        subscriptions.extend(self.tab_model.iter().filter_map(|entity| {
            let tab = self.tab_model.data::<Tab>(entity)?;
            Some(
                tab.subscription()
                    .with(entity)
                    .map(|(entity, tab_msg)| Message::TabMessage(Some(entity), tab_msg)),
            )
        }));

        if let Some(dialog) = &self.file_dialog_opt {
            subscriptions.push(dialog.subscription());
        };

        Subscription::batch(subscriptions)
    }
}

// Utilities to build a temporary file hierarchy for tests.
//
// Ideally, tests would use the cap-std crate which limits path traversal.
#[cfg(test)]
pub(crate) mod test_utils;

#[cfg(test)]
mod open_with_tests;

#[cfg(test)]
mod compress_dialog_tests;

/// Opening archives with the applications registered in a private desktop. Run through
/// `open_with_scenarios_pass_with_private_xdg_directories`.
#[cfg(all(test, feature = "desktop"))]
mod open_archive_tests;

/// Opening packages with the applications registered in a private desktop. Run through
/// `open_with_scenarios_pass_with_private_xdg_directories`.
#[cfg(all(test, feature = "desktop"))]
mod open_package_tests;

#[cfg(test)]
mod new_from_template_tests;

#[cfg(test)]
mod extract_tests;

#[cfg(test)]
mod sidebar_tests;

#[cfg(test)]
mod git_badge_tests;

#[cfg(test)]
mod item_location_tests;

#[cfg(test)]
mod search_activity_tests;

#[cfg(test)]
mod split_view_tests;

#[cfg(test)]
mod header_tests;
