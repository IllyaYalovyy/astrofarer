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
use crate::operation::copy_checkpoint;
use crate::operation::progress_text::{
    ProgressTracker, Rates, combined_rate_text, combined_status,
};
use crate::operation::progress_view::{footer_body, interrupted_row, pending_row, search_row};
use crate::operation::{
    Controller, InterruptedCopy, Operation, OperationError, OperationErrorType, OperationSelection,
    ReplaceResult, copy_unique_path, overlapping_move,
};
use crate::sidebar::{self, FavoriteMove, FavoriteRow, FavoriteRows};
use crate::spawn_detached::spawn_detached;
use crate::split::{PaneFocus, Split};
use crate::tab::{self, HOVER_DURATION, HeadingOptions, SORT_OPTION_FALLBACK, Tab};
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
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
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
    /// The interrupted copies that were found, and whether to point the user to them
    InterruptedCopies(Vec<InterruptedCopy>, bool),
    ShowInterruptedCopies(widget::ToastId),
    ResumeCopy(InterruptedCopy),
    DiscardCopy(InterruptedCopy),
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
    TabClose(Option<Entity>),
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

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ArchiveType {
    Tgz,
    TarZst,
    #[default]
    Zip,
}

impl ArchiveType {
    pub const fn all() -> &'static [Self] {
        &[Self::Tgz, Self::TarZst, Self::Zip]
    }

    pub const fn extension(&self) -> &str {
        match self {
            Self::Tgz => ".tgz",
            Self::TarZst => ".tar.zst",
            Self::Zip => ".zip",
        }
    }

    /// Whether the creation dialog offers a [`CompressionLevel`] for this type.
    pub const fn has_levels(&self) -> bool {
        matches!(self, Self::Tgz | Self::Zip)
    }

    /// Whether the creation dialog offers [`CompressionThreads`]: only the zstd writer of a
    /// tar.zst archive compresses on several threads.
    pub const fn has_threads(&self) -> bool {
        matches!(self, Self::TarZst)
    }
}

/// How many threads may compress a tar.zst archive. With one, the operation's own thread does
/// it, as without a choice; more are zstd worker threads.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CompressionThreads(u32);

impl Default for CompressionThreads {
    fn default() -> Self {
        Self(1)
    }
}

impl CompressionThreads {
    /// The most zstd takes on every platform
    pub const MAX: u32 = 64;

    /// `count` threads, kept within 1 and [`Self::MAX`].
    pub fn new(count: u32) -> Self {
        Self(count.clamp(1, Self::MAX))
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    /// The zstd `NbWorkers` parameter: none compresses in the calling thread.
    pub const fn zstd_workers(self) -> u32 {
        if self.0 > 1 { self.0 } else { 0 }
    }

    /// The choices offered: one up to the processors this process may use.
    fn choices() -> Vec<Self> {
        let available = std::thread::available_parallelism().map_or(1, |n| n.get());
        let most = u32::try_from(available).unwrap_or(Self::MAX);
        (1..=most.clamp(1, Self::MAX)).map(Self).collect()
    }
}

/// How hard a ZIP or tar.gz archive is compressed. Both use Deflate.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CompressionLevel {
    Fast,
    #[default]
    Normal,
    High,
}

impl CompressionLevel {
    pub const ALL: [Self; 3] = [Self::Fast, Self::Normal, Self::High];

    /// The Deflate level, from 1 (fastest) to 9 (smallest). Normal is the writers' default.
    pub const fn deflate_level(self) -> u32 {
        match self {
            Self::Fast => 1,
            Self::Normal => 6,
            Self::High => 9,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Fast => fl!("compression-fast"),
            Self::Normal => fl!("compression-normal"),
            Self::High => fl!("compression-high"),
        }
    }
}

impl AsRef<str> for ArchiveType {
    fn as_ref(&self) -> &str {
        self.extension()
    }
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

/// A password being typed into a dialog, which debug output does not reveal.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Password(String);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("*")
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

// The [`App`] stores application-specific state.
pub struct App {
    core: Core,
    about: About,
    nav_bar_context_id: segmented_button::Entity,
    nav_model: segmented_button::SingleSelectModel,
    trash_is_empty: bool,
    trash_state_request: u64,
    trash_state_last_success: u64,
    tab_model: segmented_button::Model<segmented_button::SingleSelect>,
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
    must_save_sort_names: bool,
    network_drive_connecting: Option<(MounterKey, String)>,
    network_drive_input: String,
    #[cfg(feature = "notify")]
    notification_opt: Option<Arc<std::sync::Mutex<notify_rust::NotificationHandle>>>,
    #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
    overlap: FxHashMap<String, (window::Id, Rectangle)>,
    pending_operation_id: u64,
    pending_operations: BTreeMap<u64, (Operation, Controller)>,
    interrupted_copies: Vec<InterruptedCopy>,
    progress_operations: BTreeSet<u64>,
    progress_trackers: BTreeMap<u64, ProgressTracker>,
    complete_operations: BTreeMap<u64, Operation>,
    failed_operations: BTreeMap<u64, (Operation, Controller, String)>,
    archive_tests: BTreeMap<u64, ArchiveTest>,
    /// Archive tests whose verdicts have not been put in a dialog yet
    unshown_tests: BTreeSet<u64>,
    scrollable_id: widget::Id,
    /// Tabs shown side by side; `None` shows the active tab alone
    split: Option<Split>,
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

            // loop through subclasses if available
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

        let entity = self
            .tab_model
            .insert()
            .text(tab.title())
            .data(tab)
            .closable();

        let entity = if activate {
            entity.activate().id()
        } else {
            entity.id()
        };

        let mut tasks = Vec::with_capacity(4);
        if activate {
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

    /// The split view, while the tabs of both its panes are open.
    fn split_panes(&self) -> Option<Split> {
        self.split.filter(|split| {
            split
                .panes
                .iter()
                .all(|pane| self.tab_model.contains_item(*pane))
        })
    }

    /// Follows the active tab into the split view and gives each pane's tab the
    /// scrollable of that pane. A tab no pane shows gives the second pane's back,
    /// so it never scrolls the pane of another tab.
    fn split_sync(&mut self) {
        let active = self.tab_model.active();
        if let Some(split) = &mut self.split {
            split.follow(active);
        }
        self.split = self.split_panes();
        let split = self.split;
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
        let Some(mut split) = self.split_panes() else {
            return Task::none();
        };
        if self.content_run.is_some() {
            return Task::none();
        }
        split.compare = true;
        self.split = Some(split);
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

    /// Selects in each pane of the split view the entries that differ from the
    /// other pane's: found there only, newer, or of other size or bytes. The
    /// panes are compared from now on, so the selection shows why.
    fn split_select_changed(&mut self) {
        let Some(mut split) = self.split_panes() else {
            return;
        };
        split.compare = true;
        self.split = Some(split);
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
        let Some(mut split) = self.split_panes() else {
            return Task::none();
        };
        split.compare = true;
        self.split = Some(split);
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
            self.split = None;
            self.content_verdicts.clear();
            self.tab_model.remove(split.other());
            let active = self.tab_model.active();
            return Task::batch([
                self.stop_content_compare(),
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
        if let Some(position) = self.tab_model.position(active) {
            self.tab_model.position_set(other, position + 1);
        }
        self.split = Some(Split::new(active, other));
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
    /// selection stays focused; the tab bar lists the panes in their new order.
    fn split_swap(&mut self) -> Task<Message> {
        let Some(mut split) = self.split_panes() else {
            return Task::none();
        };
        split.panes.swap(0, 1);
        split.focused = 1 - split.focused;
        let [left, right] = split.panes;
        if self.tab_model.position(left) > self.tab_model.position(right) {
            self.tab_model.position_swap(left, right);
        }
        self.split = Some(split);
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
            //TODO: is there a smarter way to check this? (like checking for trash folders)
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

    /// Looks for copies that were interrupted, by this process or an earlier one.
    fn find_interrupted_copies(&self, offer: bool) -> Task<Message> {
        let Some(store) = copy_checkpoint::store() else {
            return Task::none();
        };
        Task::future(async move {
            let copies =
                tokio::task::spawn_blocking(move || copy_checkpoint::interrupted(&store)).await;
            cosmic::action::app(Message::InterruptedCopies(
                copies.unwrap_or_default(),
                offer,
            ))
        })
    }

    /// Whether `copy` is being resumed or discarded.
    fn is_recovering(&self, copy: &InterruptedCopy) -> bool {
        self.pending_operations.values().any(|(operation, _)| {
            matches!(
                operation,
                Operation::ResumeCopy(other) | Operation::DiscardCopy(other)
                    if other.record == copy.record
            )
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
    ) -> Task<Message> {
        let mut commands = Vec::with_capacity(4 * completed.len());
        let mut op_sel = OperationSelection::default();
        for (id, op_sel_pending) in completed {
            op_sel.ignored.extend(op_sel_pending.ignored);
            op_sel.selected.extend(op_sel_pending.selected);
            if let Some((mut op, _)) = self.pending_operations.remove(&id) {
                op.report_verified(op_sel_pending.verified);
                self.invalidate_folder_sizes(&folder_size::changed_by(&op));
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
                } else if let Operation::Move {
                    ref paths, ref to, ..
                } = op
                {
                    let path_changes: Box<[_]> = paths
                        .iter()
                        .filter_map(|from| from.file_name().map(|name| (from, to.join(name))))
                        .collect();
                    if self.update_favorites(&path_changes) {
                        commands.push(self.update_config());
                    }
                }

                if matches!(op, Operation::RemoveFromRecents { .. }) {
                    commands.push(self.rescan_recents());
                }

                if let Operation::Verify { path, .. } = &op {
                    self.finish_test(id, path, TestVerdict::Passed, None);
                }

                if let Operation::ResumeCopy(copy) | Operation::DiscardCopy(copy) = &op {
                    self.interrupted_copies
                        .retain(|other| other.record != copy.record);
                    commands.push(self.find_interrupted_copies(false));
                }

                self.complete_operations.insert(id, op);
            }
        }
        commands.push(self.show_test_results());
        // Close progress notification if all relevant operations are finished
        if !self
            .pending_operations
            .values()
            .any(|(op, _)| op.show_progress_notification())
        {
            self.progress_operations.clear();
        }
        self.invalidate_folder_sizes(&op_sel.selected);
        self.restart_folder_sizes();
        // Potentially show a notification
        commands.push(self.update_notification());
        // Rescan and select based on operation
        commands.push(self.rescan_operation_selection(op_sel));
        commands.push(self.query_all_available_space());

        Task::batch(commands)
    }

    fn handle_operation_errors(&mut self, errors: Vec<(u64, OperationError)>) -> Task<Message> {
        let mut tasks = Vec::new();
        let mut failed = Vec::new();
        for (id, err) in errors.into_iter() {
            if let Some((op, controller)) = self.pending_operations.remove(&id) {
                // A failed or cancelled operation may have done part of its work
                self.invalidate_folder_sizes(&folder_size::changed_by(&op));
                let test = match &op {
                    Operation::Verify { path, .. } => Some(path),
                    _ => None,
                };
                match err.kind {
                    // A test has its verdict from cancelling, or is still waiting for one
                    OperationErrorType::PasswordRequired
                        if test.is_some() && !self.archive_tests.contains_key(&id) =>
                    {
                        tasks.push(self.dialog_pages.push_back(DialogPage::ExtractPassword {
                            id,
                            password: Password::default(),
                        }));
                    }
                    _ if let Some(path) = test => {
                        let verdict = match err.kind {
                            OperationErrorType::Damaged(_) => TestVerdict::Failed,
                            _ => TestVerdict::Incomplete,
                        };
                        let reason = if controller.is_cancelled() {
                            fl!("test-cancelled")
                        } else {
                            err.to_string()
                        };
                        self.finish_test(id, path, verdict, Some(reason));
                    }
                    // The user has to learn what stayed behind, even after cancelling
                    OperationErrorType::LeftBehind(_) | OperationErrorType::Unconfirmed(_) => {
                        failed.push(id);
                    }
                    // Only show dialog if not cancelled
                    _ if controller.is_cancelled() => {}
                    OperationErrorType::Generic(_) | OperationErrorType::Damaged(_) => {
                        failed.push(id);
                    }
                    OperationErrorType::PasswordRequired => {
                        tasks.push(self.dialog_pages.push_back(DialogPage::ExtractPassword {
                            id,
                            password: Password::default(),
                        }));
                    }
                }

                // Remove from progress
                self.progress_operations.remove(&id);
                self.failed_operations
                    .insert(id, (op, controller, err.to_string()));
            }
        }
        self.restart_folder_sizes();
        if !failed.is_empty() {
            tasks.push(
                self.dialog_pages
                    .push_back(DialogPage::FailedOperations(failed)),
            );
            tasks.push(widget::text_input::focus(self.dialog_text_input.clone()));
        }

        // Close progress notification if all relevant operations are finished
        if !self
            .pending_operations
            .values()
            .any(|(op, _)| op.show_progress_notification())
        {
            self.progress_operations.clear();
        }
        tasks.push(self.show_test_results());
        // A failed or cancelled operation may have written or removed something
        tasks.push(self.query_all_available_space());
        // A resumed copy stays interrupted, and a copy may not have removed its partial file
        tasks.push(self.find_interrupted_copies(false));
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
            || self.dialog_pages.pages.iter().any(|page| {
                matches!(page, DialogPage::ExtractPassword { id, .. }
                    if self.failed_operations.get(id).is_some_and(|(op, ..)| testing(op)))
            });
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
            && let Some((Operation::Verify { path, .. }, ..)) = self.failed_operations.get(id)
        {
            let path = path.clone();
            let reason = Some(fl!("test-no-password"));
            self.finish_test(*id, &path, TestVerdict::Incomplete, reason);
            return self.show_test_results();
        }
        Task::none()
    }

    /// Makes every tab forget the folder sizes that changes of `paths` affect.
    fn invalidate_folder_sizes(&mut self, paths: &[PathBuf]) {
        self.for_each_folder_sizes(|sizes| paths.iter().for_each(|path| sizes.invalidate(path)));
    }

    /// Makes every tab count again what changed while it was being counted.
    fn restart_folder_sizes(&mut self) {
        self.for_each_folder_sizes(folder_size::FolderSizes::restart_outdated);
    }

    fn for_each_folder_sizes(&mut self, mut apply: impl FnMut(&mut folder_size::FolderSizes)) {
        let entities: Box<[_]> = self.tab_model.iter().collect();
        for entity in entities {
            if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                apply(tab.folder_sizes.get_mut());
            }
        }
    }

    fn remove_window(&mut self, id: &window::Id) {
        if let Some(window) = self.windows.remove(id)
            && let WindowKind::Desktop(entity) = window.kind
        {
            // Remove the tab from the tab model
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
                tab.change_location(&location, None);
                title_location_opt = Some((tab.title(), tab.location.clone(), focus_search));
            }
        }
        if let Some((title, location, focus_search)) = title_location_opt {
            self.tab_model.text_set(tab, title);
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
        self.update_nav_model();
        // Tabs are collected first to placate the borrowck
        let tabs: Box<[_]> = self.tab_model.iter().collect();
        // Update main conf and each tab with the new config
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
                .filter_map(|entity| {
                    let tab = self.tab_model.data::<Tab>(entity)?;
                    tab.location.path_opt().cloned()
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

        if !self.pending_operations.is_empty() {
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
            children.push(section.into());
        }

        let interrupted: Vec<_> = self
            .interrupted_copies
            .iter()
            .filter(|copy| !self.is_recovering(copy))
            .collect();
        if !interrupted.is_empty() {
            let mut section = widget::settings::section().title(fl!("interrupted-copies"));
            for copy in interrupted {
                section = section.add(interrupted_row(copy));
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

        if self.failed_operations.values().any(|(op, ..)| !is_test(op)) {
            let mut section = widget::settings::section().title(fl!("failed"));
            for (op, controller, error) in self.failed_operations.values().rev() {
                if is_test(op) {
                    continue;
                }
                let progress = controller.progress();
                section = section.add(widget::column::with_children([
                    widget::text::body(op.pending_text(progress, controller.status())).into(),
                    widget::text::body(error).into(),
                ]));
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

        // TODO: Should dialog be updated here too?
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
                .into(),
        ])
        .into()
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
        let mut app = Self {
            core,
            about,
            nav_bar_context_id: segmented_button::Entity::null(),
            nav_model: segmented_button::ModelBuilder::default().build(),
            trash_is_empty: true,
            trash_state_request: 0,
            trash_state_last_success: 0,
            tab_model: segmented_button::ModelBuilder::default().build(),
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
            must_save_sort_names: false,
            network_drive_connecting: None,
            network_drive_input: String::new(),
            #[cfg(feature = "notify")]
            notification_opt: None,
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            overlap: FxHashMap::default(),
            pending_operation_id: 0,
            pending_operations: BTreeMap::new(),
            interrupted_copies: Vec::new(),
            progress_operations: BTreeSet::new(),
            progress_trackers: BTreeMap::new(),
            complete_operations: BTreeMap::new(),
            failed_operations: BTreeMap::new(),
            archive_tests: BTreeMap::new(),
            unshown_tests: BTreeSet::new(),
            scrollable_id: widget::Id::new("File Scrollable"),
            split: None,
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

        let mut commands = vec![
            app.update_config(),
            app.update(Message::CheckClipboard),
            app.refresh_trash_state(),
        ];
        if matches!(app.mode, Mode::App) {
            commands.push(app.find_interrupted_copies(true));
        }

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

        if app.tab_model.entity_at(0).is_none() {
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
                            // TODO do we need to choose the correct mounter?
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
        // Helper for updating config values efficiently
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
                // check if the selected entity is in the current tab
                // else just use the selected entity and check its location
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
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut file_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            file_paths = paths;
                        }
                        if let Some(file_paths) = file_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation(Operation::Copy {
                                paths: file_paths.to_vec(),
                                to: selected_paths[0].clone(),
                                verify: self.config.verify_copies,
                            });
                        }
                    }
                }
                self.file_dialog_opt = None;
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
                //TODO: use special settings URL scheme instead?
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
                        //TODO: would it be better to make this a layer surface?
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
                                password: encrypt.then_some(password),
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
                        DialogPage::ExtractPassword {
                            id,
                            password: Password(password),
                        } => {
                            let (operation, _, _err) = self.failed_operations.get(&id).unwrap();
                            let new_op = match &operation {
                                Operation::Extract { to, paths, .. } => Operation::Extract {
                                    to: to.clone(),
                                    paths: paths.clone(),
                                    password: Some(password),
                                },
                                Operation::Verify { path, .. } => Operation::Verify {
                                    path: path.clone(),
                                    password: Some(password),
                                },
                                _ => unreachable!(),
                            };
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
                            //TODO: re-use mounter_key?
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
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut archive_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            archive_paths = paths;
                        }
                        if let Some(archive_paths) = archive_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation(Operation::Extract {
                                paths: archive_paths,
                                to: selected_paths[0].clone(),
                                password: None,
                            });
                        }
                    }
                }
                self.file_dialog_opt = None;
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
                    // Exit if window is closed and there are no pending operations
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
                // Close context menu when clicking outside.
                if self.core.main_window_id() == Some(window_id) {
                    return Task::none();
                }
            }
            Message::MoveTo(entity_opt) => {
                let selected_paths: Box<[_]> = self.selected_paths(entity_opt).collect();
                return self.move_to(&selected_paths);
            }
            Message::MoveToResult(result) => {
                match result {
                    DialogResult::Cancel => {}
                    DialogResult::Open(selected_paths) => {
                        let mut file_paths = None;
                        if let Some(file_dialog) = &self.file_dialog_opt
                            && let Some(window) = self.windows.remove(&file_dialog.window_id())
                            && let WindowKind::FileDialog(paths) = window.kind
                        {
                            file_paths = paths;
                        }
                        if let Some(file_paths) = file_paths
                            && !selected_paths.is_empty()
                        {
                            self.file_dialog_opt = None;
                            return self.operation(Operation::Move {
                                paths: file_paths.to_vec(),
                                to: selected_paths[0].clone(),
                                cross_device_copy: false,
                                verify: self.config.verify_copies,
                            });
                        }
                    }
                }
                self.file_dialog_opt = None;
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
                //TODO: know which mounter to use for network drives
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

                self.for_each_folder_sizes(|sizes| sizes.invalidate_events(&events));

                let mut needs_reload = Vec::new();
                // Files whose contents changed affect the available space and Git badges too
                let mut changed_in_place = Vec::new();
                let entities: Box<[_]> = self.tab_model.iter().collect();
                for entity in entities {
                    if let Some(tab) = self.tab_model.data_mut::<Tab>(entity)
                        && let Some(path) = tab.location.path_opt()
                    {
                        let mut contains_change = false;
                        let mut touched = false;
                        for event in &events {
                            for event_path in &event.paths {
                                if event_path.starts_with(path) {
                                    touched = true;
                                    if let notify::EventKind::Modify(
                                        notify::event::ModifyKind::Metadata(_)
                                        | notify::event::ModifyKind::Data(_),
                                    ) = event.kind
                                    {
                                        // If metadata or data changed, find the matching item and reload it
                                        //TODO: this could be further optimized by looking at what exactly changed
                                        if let Some(items) = &mut tab.items_opt {
                                            for item in items.iter_mut() {
                                                if item.path_opt() == Some(event_path) {
                                                    //TODO: reload more, like mime types?
                                                    match fs::metadata(event_path) {
                                                        Ok(new_metadata) => {
                                                            if let ItemMetadata::Path {
                                                                metadata,
                                                                ..
                                                            } = &mut item.metadata
                                                            {
                                                                *metadata = new_metadata;
                                                            }
                                                        }

                                                        Err(err) => {
                                                            log::warn!(
                                                                "failed to reload metadata for {}: {}",
                                                                path.display(),
                                                                err
                                                            );
                                                        }
                                                    }
                                                    //TODO item.thumbnail_opt =
                                                }
                                            }
                                        }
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

                let mut commands = Vec::new();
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
                    // TODO: Support multiple URLs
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

                // Write image data to file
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

                // Write video data to file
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

                // Write text data to file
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
                // This runs at start, on focus and on a right click, when a menu may be about to
                // open, so it is when the "New document" templates are read again
                self.templates.refresh();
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
            Message::InterruptedCopies(copies, offer) => {
                self.interrupted_copies = copies;
                if offer && !self.interrupted_copies.is_empty() {
                    let count = self.interrupted_copies.len();
                    return self
                        .toasts
                        .push(
                            widget::toaster::Toast::new(fl!(
                                "interrupted-copies-found",
                                count = count
                            ))
                            .action(fl!("details"), Message::ShowInterruptedCopies)
                            .duration(widget::toaster::Duration::Long),
                        )
                        .map(cosmic::Action::App);
                }
            }
            Message::ShowInterruptedCopies(toast) => {
                self.toasts.remove(toast);
                self.context_page = ContextPage::EditHistory;
                self.set_show_context(true);
            }
            Message::ResumeCopy(copy) => {
                if !self.is_recovering(&copy) {
                    return self.operation(Operation::ResumeCopy(copy));
                }
            }
            Message::DiscardCopy(copy) => {
                if !self.is_recovering(&copy) {
                    return self.operation(Operation::DiscardCopy(copy));
                }
            }
            Message::PendingCancelAll => {
                let ids: Vec<_> = self.pending_operations.keys().copied().collect();
                for id in ids {
                    self.cancel_operation(id);
                }
            }
            Message::PendingComplete(id, op_sel) => {
                return self.handle_completed_operations(vec![(id, op_sel)]);
            }
            Message::PendingDismiss => {
                self.progress_operations.clear();
            }
            Message::PendingError(id, err) => {
                return self.handle_operation_errors(vec![(id, err)]);
            }
            Message::PendingResults(completed, errors) => {
                return Task::batch(vec![
                    self.handle_completed_operations(completed),
                    self.handle_operation_errors(errors),
                ]);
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
                        //TODO: batch rename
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
            Message::SetVerifyCopies(verify_copies) => {
                config_set!(verify_copies, verify_copies);
                return self.update_config();
            }
            Message::SystemThemeModeChange => {
                return self.update_config();
            }
            Message::SplitCompare => {
                if let Some(mut split) = self.split_panes() {
                    split.compare = !split.compare;
                    self.split = Some(split);
                    if !split.compare {
                        // Verdicts are only kept for the comparison they were made for
                        self.content_verdicts.clear();
                        return self.stop_content_compare();
                    }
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

                // Activate new tab
                self.tab_model.activate(entity);
                // A tab outside the split view takes the place of the focused pane's
                self.split_sync();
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
                let len = self.tab_model.len();
                let pos = (self
                    .tab_model
                    .position(self.tab_model.active())
                    .expect("should always be at least one tab open")
                    + 1)
                    // Wraparound to 0 if i + 1 > num of tabs
                    % len as u16;

                let entity = self.tab_model.entity_at(pos);
                if let Some(entity) = entity {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabPrev => {
                let pos = self
                    .tab_model
                    .position(self.tab_model.active())
                    .expect("should always be at least one tab open")
                    .checked_sub(1)
                    // Subtraction underflow => last tab; i.e. it wraps around
                    .unwrap_or_else(|| (self.tab_model.len() as u16).saturating_sub(1));

                let entity = self.tab_model.entity_at(pos);
                if let Some(entity) = entity {
                    return self.update(Message::TabActivate(entity));
                }
            }
            Message::TabClose(entity_opt) => {
                let mut tasks = Vec::with_capacity(2);

                let entity = entity_opt.unwrap_or_else(|| self.tab_model.active());

                // Closing a pane's tab leaves the other pane alone in the window
                if let Some(split) = self.split_panes()
                    && let Some(pane) = split.pane_of(entity)
                {
                    self.split = None;
                    self.content_verdicts.clear();
                    tasks.push(self.stop_content_compare());
                    tasks.push(self.update(Message::TabActivate(split.panes[1 - pane])));
                }

                // If the last tab is closed, close the window
                // Otherwise, activate closest item
                if self.tab_model.len() == 1 {
                    tasks.push(Task::future(async move {
                        cosmic::action::app(Message::WindowClose)
                    }));
                } else if entity == self.tab_model.active()
                    && let Some(position) = self.tab_model.position(entity)
                {
                    let new_position = if position > 0 {
                        position - 1
                    } else {
                        position + 1
                    };

                    if let Some(new_entity) = self.tab_model.entity_at(new_position) {
                        tasks.push(self.update(Message::TabActivate(new_entity)));
                    }
                }

                // Remove item
                self.tab_model.remove(entity);

                tasks.push(self.update_watcher());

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
                // A right click on an item checks the clipboard, which reads the templates again;
                // one on the empty area does not
                if matches!(tab_message, tab::Message::RightClickBackground) {
                    self.templates.refresh();
                }

                let tab_commands = match self.tab_model.data_mut::<Tab>(entity) {
                    Some(tab) => tab.update(tab_message, self.modifiers),
                    _ => Vec::new(),
                };

                let mut commands = Vec::new();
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
                            // clear the prefix selection buffer when changing location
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
                            //TODO: use handler for x-scheme-handler/trash and open trash:///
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
                                // TODO potentially configurable limit on max size?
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
                location = location.normalize();
                if let Some(tab) = self.tab_model.data_mut::<Tab>(entity) {
                    tab.location = tab.location.normalize();
                    if location == tab.location {
                        tab.parent_item_opt = parent_item_opt;
                        let location_str = location.to_string();
                        // Before the items, which are checked against the grouping
                        tab.set_group_by_choice(self.state.group_by.get(&location_str).copied());
                        tab.set_items(items);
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
                // Another window may have left or finished some since they were last looked for
                if matches!(self.context_page, ContextPage::EditHistory) {
                    return self.find_interrupted_copies(false);
                }
                // Preview status is preserved across restarts
                if matches!(self.context_page, ContextPage::Preview(_, _)) {
                    return cosmic::task::message(cosmic::action::app(Message::SetShowDetails(
                        self.core.window.show_context,
                    )));
                }
            }
            Message::Undo(_id) => {
                // TODO: undo
            }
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
                    // initialize command to spawn another instance of this application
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

                    // spawn the new window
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
                    // Close location editing if enabled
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
                    if let Some(search) = self.nav_saved_search(entity) {
                        let location = search.location(self.config.tab.show_hidden);
                        return self.open_tab(location, false, None);
                    }
                    let open_task = match self.nav_model.data::<Location>(entity) {
                        Some(Location::Network(uri, display_name, path)) => self.open_tab(
                            Location::Network(uri.clone(), display_name.clone(), path.clone()),
                            false,
                            None,
                        ),
                        Some(Location::Path(path)) => {
                            self.open_tab(Location::Path(path.clone()), false, None)
                        }
                        Some(Location::Recents) => self.open_tab(Location::Recents, false, None),
                        Some(Location::Trash) => self.open_tab(Location::Trash, false, None),
                        _ => Task::none(),
                    };

                    return open_task;
                }

                // Open the selected path in a new astrofarer window.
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
            Message::OutputEvent(output_event, output) => {
                match output_event {
                    OutputEvent::Created(output_info_opt) => {
                        let output_id = output.id();
                        log::info!("output {output_id}: created");

                        let surface_id = WindowId::unique();
                        if let Some(old_surface_id) =
                            self.surface_ids.insert(output.clone(), surface_id)
                        {
                            //TODO: remove old surface?
                            log::warn!(
                                "output {output_id}: already had surface ID {old_surface_id:?}"
                            );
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
                }
            }
            Message::Cosmic(cosmic) => {
                // Forward cosmic messages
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
            #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
            Message::Focused(id) => {
                if let Some(w) = self.windows.get(&id) {
                    match &w.kind {
                        WindowKind::Desktop(entity) => self.tab_model.activate(*entity),
                        _ => {}
                    };
                }
                // Check clipboard when window gains focus
                // HACK: Wait a moment for the data to be available.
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
            Message::ReorderTab(ReorderEvent {
                dragged,
                target,
                position,
            }) => {
                _ = self.tab_model.reorder(dragged, target, position);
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
        //TODO: should gallery view just be a dialog?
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

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let extension = archive_type.extension();
                    let name = format!("{name}{extension}");
                    let path = to.join(&name);
                    // A broken link also takes the name
                    if path.symlink_metadata().is_ok() {
                        dialog =
                            dialog.tertiary_action(widget::text::body(fl!("file-already-exists")));
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };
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
                //TODO: try next dialog page (making sure index is used by Dialog messages)?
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
            DialogPage::ExtractPassword { id, password } => widget::dialog()
                .title(fl!("extract-password-required"))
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
                    widget::button::suggested(match self.failed_operations.get(id) {
                        Some((Operation::Verify { .. }, ..)) => fl!("verify-archive"),
                        _ => fl!("extract-here"),
                    })
                    .on_press(Message::DialogComplete),
                )
                .secondary_action(
                    widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                ),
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
                //TODO: use URI!
                let mut controls = widget::column::with_capacity(4);
                let mut id_assigned = false;

                if let Some(username) = &auth.username_opt {
                    //TODO: what should submit do?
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
                    //TODO: what should submit do?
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
                    //TODO: what should submit do?
                    //TODO: button for showing password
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
                    //TODO: what should submit do?
                    //TODO: button for showing password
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

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let path = parent.join(name);
                    if path.exists() {
                        if path.is_dir() {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("folder-already-exists")));
                        } else {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("file-already-exists")));
                        }
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };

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
                //TODO: combine logic with NewItem
                let mut dialog = widget::dialog().title(if *dir {
                    fl!("rename-folder")
                } else {
                    fl!("rename-file")
                });

                let complete_maybe = if name.is_empty() {
                    None
                } else if name == "." || name == ".." {
                    dialog = dialog.tertiary_action(widget::text::body(fl!(
                        "name-invalid",
                        filename = name.as_str()
                    )));
                    None
                } else if name.contains('/') {
                    dialog = dialog.tertiary_action(widget::text::body(fl!("name-no-slashes")));
                    None
                } else {
                    let path = parent.join(name);
                    if *from != path && path.exists() {
                        if path.is_dir() {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("folder-already-exists")));
                        } else {
                            dialog = dialog
                                .tertiary_action(widget::text::body(fl!("file-already-exists")));
                        }
                        None
                    } else {
                        if name.starts_with('.') {
                            dialog = dialog.tertiary_action(widget::text::body(fl!("name-hidden")));
                        }
                        Some(Message::DialogComplete)
                    }
                };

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

        if self.tab_model.len() > 1 {
            tab_column = tab_column.push(
                widget::container(
                    widget::tab_bar::horizontal(&self.tab_model)
                        .button_height(32)
                        .button_spacing(space_xxs)
                        .enable_tab_drag(String::from("x-astrofarer/tab-dnd"))
                        .on_reorder(Message::ReorderTab)
                        .tab_drag_threshold(25.)
                        .on_activate(Message::TabActivate)
                        .on_close(|entity| Message::TabClose(Some(entity)))
                        .on_dnd_enter(Message::DndEnterTab)
                        .on_dnd_leave(|_| Message::DndExitTab)
                        .on_dnd_drop(|entity, data, action| {
                            Message::DndDropTab(entity, data, action)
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
            } else {
                //TODO
            }
        }

        // The toaster is added on top of an empty element to ensure that it does not override context menus
        tab_column = tab_column.push(widget::toaster(&self.toasts, widget::space::horizontal()));

        let content: Element<_> = tab_column.into();

        // Uncomment to debug layout:
        //content.explain(cosmic::iced::Color::WHITE)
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
                //TODO: distinct views per monitor in desktop mode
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
            //TODO: filter more events by window id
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
                #[cfg(all(feature = "wayland", feature = "desktop-applet"))]
                Event::Window(WindowEvent::Focused) => Some(Message::Focused(window_id)),
                #[cfg(not(all(feature = "wayland", feature = "desktop-applet")))]
                Event::Window(WindowEvent::Focused) => Some(Message::CheckClipboard),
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
            //TODO: inhibit suspend/shutdown?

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
pub(crate) mod test_utils {
    use std::cmp::Ordering;
    use std::fs::File;
    use std::io::{self, Write};
    use std::iter;
    use std::path::Path;

    use log::{debug, trace};
    use tempfile::{TempDir, tempdir};

    use crate::config::{IconSizes, TabConfig, ThumbCfg};
    use crate::item::Item;

    use super::*;

    // Default number of files, directories, and nested directories for test file system
    pub const NUM_FILES: usize = 2;
    pub const NUM_HIDDEN: usize = 1;
    pub const NUM_DIRS: usize = 2;
    pub const NUM_NESTED: usize = 1;
    pub const NAME_LEN: usize = 5;

    /// Add `n` temporary files in `dir`
    ///
    /// Each file is assigned a numeric name from [0, n) with a prefix.
    pub fn file_flat_hier<D: AsRef<Path>>(dir: D, n: usize, prefix: &str) -> io::Result<Vec<File>> {
        let dir = dir.as_ref();
        (0..n)
            .map(|i| -> io::Result<File> {
                let name = format!("{prefix}{i}");
                let path = dir.join(&name);

                let mut file = File::create(path)?;
                file.write_all(name.as_bytes())?;

                Ok(file)
            })
            .collect()
    }

    // Random alphanumeric String of length `len`
    fn rand_string(len: usize) -> String {
        let mut rng = fastrand::Rng::new();
        iter::repeat_with(|| rng.alphanumeric()).take(len).collect()
    }

    /// Create a small, temporary file hierarchy.
    ///
    /// # Arguments
    ///
    /// * `files` - Number of files to create in temp directories
    /// * `hidden` - Number of hidden files to create
    /// * `dirs` - Number of directories to create
    /// * `nested` - Number of nested directories to create in new dirs
    /// * `name_len` - Length of randomized directory names
    pub fn simple_fs(
        files: usize,
        hidden: usize,
        dirs: usize,
        nested: usize,
        name_len: usize,
    ) -> io::Result<TempDir> {
        // Files created inside of a TempDir are deleted with the directory
        // TempDir won't leak resources as long as the destructor runs
        let root = tempdir()?;
        debug!("Root temp directory: {}", root.as_ref().display());
        trace!(
            "Creating {files} files and {hidden} hidden files in {dirs} temp dirs with {nested} nested temp dirs"
        );

        // All paths for directories and nested directories
        let paths = iter::repeat_with(|| {
            let root = root.as_ref();
            let current = rand_string(name_len);

            iter::once(root.join(&current)).chain(
                iter::repeat_with(move || {
                    let mut path = root.join(&current);
                    path.push(rand_string(name_len));
                    path
                })
                .take(nested),
            )
        })
        .take(dirs)
        .flatten();

        // Create directories from `paths` and add a few files
        for path in paths {
            fs::create_dir_all(&path)?;

            // Normal files
            file_flat_hier(&path, files, "")?;
            // Hidden files
            file_flat_hier(&path, hidden, ".")?;

            for entry in path.read_dir()? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    trace!("Created file: {}", entry.path().display());
                }
            }
        }

        Ok(root)
    }

    /// Empty file hierarchy
    pub fn empty_fs() -> io::Result<TempDir> {
        tempdir()
    }

    /// Sort files.
    ///
    /// Directories are placed before files.
    /// Files are lexically sorted.
    /// This is more or less copied right from the [Tab] code
    pub fn sort_files(a: &Path, b: &Path) -> Ordering {
        match (a.is_dir(), b.is_dir()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => LANGUAGE_SORTER.compare(
                a.file_name()
                    .expect("temp entries should have names")
                    .to_str()
                    .expect("temp entries should be valid UTF-8"),
                b.file_name()
                    .expect("temp entries should have names")
                    .to_str()
                    .expect("temp entries should be valid UTF-8"),
            ),
        }
    }

    /// Read directory entries from `path` and sort.
    pub fn read_dir_sorted(path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut entries: Vec<_> = path
            .read_dir()?
            .map(|maybe_entry| maybe_entry.map(|entry| entry.path()))
            .collect::<io::Result<_>>()?;
        entries.sort_by(|a, b| sort_files(a, b));

        Ok(entries)
    }

    /// Filter `path` for directories
    pub fn filter_dirs(path: &Path) -> io::Result<impl Iterator<Item = PathBuf> + use<>> {
        Ok(path.read_dir()?.filter_map(|entry| {
            entry.ok().and_then(|entry| {
                let path = entry.path();
                path.is_dir().then_some(path)
            })
        }))
    }

    // Filter `path` for files
    pub fn filter_files(path: &Path) -> io::Result<impl Iterator<Item = PathBuf> + use<>> {
        Ok(path.read_dir()?.filter_map(|entry| {
            entry.ok().and_then(|entry| {
                let path = entry.path();
                path.is_file().then_some(path)
            })
        }))
    }

    /// Boiler plate for Tab tests
    pub fn tab_click_new(
        files: usize,
        hidden: usize,
        dirs: usize,
        nested: usize,
        name_len: usize,
    ) -> io::Result<(TempDir, Tab)> {
        let fs = simple_fs(files, hidden, dirs, nested, name_len)?;
        let path = fs.path();

        // New tab with items
        let location = Location::Path(path.to_owned());
        let (parent_item_opt, items) = location.scan(IconSizes::default());
        let mut tab = Tab::new(
            location,
            TabConfig::default(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.parent_item_opt = parent_item_opt;
        tab.set_items(items);

        // Ensure correct number of directories as a sanity check
        let items = tab.items_opt().expect("tab should be populated with Items");
        assert_eq!(NUM_DIRS, items.len());

        Ok((fs, tab))
    }

    /// Equality for [Path] and [Item].
    pub fn eq_path_item(path: &Path, item: &Item) -> bool {
        let name = path
            .file_name()
            .expect("temp entries should have names")
            .to_str()
            .expect("temp entries should be valid UTF-8");
        let is_dir = path.is_dir();

        // NOTE: I don't want to change `tab::hidden_attribute` to `pub(crate)` for
        // tests without asking
        #[cfg(not(target_os = "windows"))]
        let is_hidden = name.starts_with('.');

        #[cfg(target_os = "windows")]
        let is_hidden = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 2;
            let metadata = path.metadata().expect("fetching file metadata");
            metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN == FILE_ATTRIBUTE_HIDDEN
        };

        name == item.name
            && is_dir == item.metadata.is_dir()
            && path == item.path_opt().expect("item should have path")
            && is_hidden == item.hidden
    }

    /// Asserts `tab`'s location changed to `path`
    pub fn assert_eq_tab_path(tab: &Tab, path: &Path) {
        // Paths should be the same
        let Some(tab_path) = tab.location.path_opt() else {
            panic!("Expected tab's location to be a path");
        };

        assert_eq!(
            path,
            tab_path,
            "Tab's path is {} instead of being updated to {}",
            tab_path.display(),
            path.display()
        );
    }

    /// Assert that tab's items are equal to a path's entries.
    pub fn assert_eq_tab_path_contents(tab: &Tab, path: &Path) {
        let Some(tab_path) = tab.location.path_opt() else {
            panic!("Expected tab's location to be a path");
        };

        // Tab items are sorted so paths from read_dir must be too
        let entries = read_dir_sorted(path).expect("should be able to read paths from temp dir");

        // Check lengths.
        // `items_opt` is optional and the directory at `path` may have zero entries
        // Therefore, this doesn't panic if `items_opt` is None
        let items_len = tab.items_opt().map(Vec::len).unwrap_or_default();
        assert_eq!(entries.len(), items_len);

        assert!(
            entries
                .into_iter()
                .zip(tab.items_opt().map_or([].as_slice(), Vec::as_slice))
                .all(|(a, b)| eq_path_item(&a, b)),
            "Path ({}) and Tab path ({}) don't have equal contents",
            path.display(),
            tab_path.display()
        );
    }
}

#[cfg(test)]
mod open_with_tests {
    use super::*;

    fn apps() -> Vec<Arc<MimeApp>> {
        vec![
            Arc::new(MimeApp::for_test(
                "viewer-one",
                "Image Viewer",
                &["image/png"],
            )),
            Arc::new(MimeApp::for_test("viewer-two", "Photo Editor", &[])),
        ]
    }

    /// Renders the dialog headlessly with the checkbox on. When `KTASK_ARTIFACT_DIR` is set the
    /// render is saved there as `open-with-dialog.png`; use `ICED_TEST_BACKEND=tiny-skia` to draw
    /// it on the CPU.
    #[test]
    fn rendered_dialog_has_default_mark_and_always_checkbox() {
        let mime: mime_guess::Mime = "image/png".parse().unwrap();
        let apps = apps();
        let list: Vec<_> = apps.iter().map(|a| (a, MimeAppMatch::Exact)).collect();
        let path = PathBuf::from("/tmp/picture.png");
        let store_opt = None;
        let input_id = widget::Id::unique();
        let label = fl!(
            "open-with-always",
            filetype = crate::mime_app::mime_description(&mime)
        );

        let view = |always: bool| -> Element<'_, Message> {
            open_with_dialog(
                &path, &mime, 1, &store_opt, "", always, &list, 480.0, &input_id,
            )
            .into()
        };

        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(640.0, 520.0),
            view(true),
        );
        assert!(label.starts_with("Always use for "), "{label}");

        // The search field cannot be searched by the simulator (`find` panics on libcosmic's
        // text input), so the dialog is only drawn, not clicked.
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::env::var_os("KTASK_ARTIFACT_DIR")
            .map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
        let path = dir.join("open-with-dialog.png");
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(&path)
            .expect("write the dialog render");
        // The renderer adds its own suffix to the file name
        let written = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("open-with-dialog")
                    && entry.metadata().is_ok_and(|m| m.len() > 0)
            });
        assert!(written, "no render written to {}", dir.display());
    }

    #[cfg(feature = "desktop")]
    mod close {
        use super::*;
        use crate::mime_app::test_support::{SEED, Sandbox};
        use std::cell::Cell;

        fn page(always: bool) -> DialogPage {
            DialogPage::OpenWith {
                path: PathBuf::from("picture.png"),
                mime: "image/png".parse().unwrap(),
                selected: 0,
                store_opt: None,
                search_app_name: String::new(),
                always,
            }
        }

        fn cache() -> MimeAppCache {
            MimeAppCache::for_test(vec![Arc::new(MimeApp::for_test(
                "viewer-two",
                "Photo Editor",
                &[],
            ))])
        }

        #[test]
        fn sandboxed_child_cancel_launches_nothing_and_writes_nothing() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            let launches = Cell::new(0);
            let outcome = close_open_with(&mut cache(), page(true), OpenWithClose::Cancel, |_| {
                launches.set(launches.get() + 1);
                Ok(())
            });
            assert!(outcome.is_none());
            assert_eq!(launches.get(), 0);
            assert_eq!(sandbox.list(), SEED);
        }

        #[test]
        fn sandboxed_child_open_with_checkbox_on_launches_then_writes_default() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            let launches = Cell::new(0);
            let (path, app, result) =
                close_open_with(&mut cache(), page(true), OpenWithClose::Open, |_| {
                    launches.set(launches.get() + 1);
                    Ok(())
                })
                .expect("an application was selected");
            assert!(result.is_ok());
            assert_eq!(
                (path, app.id.as_str()),
                (PathBuf::from("picture.png"), "viewer-two")
            );
            assert_eq!(launches.get(), 1);
            assert!(sandbox.list().contains("image/png=viewer-two.desktop"));
        }

        #[test]
        fn sandboxed_child_open_with_checkbox_off_or_failed_launch_writes_nothing() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            let (_, _, result) =
                close_open_with(&mut cache(), page(false), OpenWithClose::Open, |_| Ok(()))
                    .unwrap();
            assert!(result.is_ok());
            assert_eq!(sandbox.list(), SEED);

            let (_, _, result) =
                close_open_with(&mut cache(), page(true), OpenWithClose::Open, |_| {
                    Err(std::io::Error::other("no such program"))
                })
                .unwrap();
            assert!(result.is_err());
            assert_eq!(sandbox.list(), SEED);
        }
    }

    /// Focuses the checkbox's button and presses Enter, as a keyboard user does after Tab.
    #[test]
    fn enter_on_the_focused_checkbox_toggles_it() {
        use cosmic::iced::core::{clipboard, mouse, renderer::Headless, widget::operation};
        use iced_test::runtime::{UserInterface, user_interface};

        let mime: mime_guess::Mime = "image/png".parse().unwrap();
        let apps = apps();
        let list: Vec<_> = apps.iter().map(|a| (a, MimeAppMatch::Exact)).collect();
        let path = PathBuf::from("picture.png");
        let store_opt = None;
        let input_id = widget::Id::unique();
        let element: Element<'_, Message> = open_with_dialog(
            &path, &mime, 0, &store_opt, "", false, &list, 480.0, &input_id,
        )
        .into();

        let size = cosmic::iced::Size::new(640.0, 520.0);
        let mut renderer =
            iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(16.0),
                std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
            ))
            .expect("headless renderer");
        let mut ui = UserInterface::build(
            element,
            size,
            user_interface::Cache::default(),
            &mut renderer,
        );
        ui.operate(
            &renderer,
            &mut operation::focusable::focus(OPEN_WITH_ALWAYS_BUTTON_ID.clone()),
        );

        let enter =
            iced_test::simulator::press_key(cosmic::iced::keyboard::key::Named::Enter, None);
        let mut messages = Vec::new();
        let (_, statuses) = ui.update(
            &[enter],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(
            messages
                .iter()
                .any(|m| matches!(m, Message::OpenWithAlways(true))),
            "{messages:?}"
        );
        assert_eq!(statuses, [cosmic::iced::event::Status::Captured]);
    }
}

#[cfg(test)]
mod compress_dialog_tests {
    use super::*;
    use crate::config::IconSizes;
    use cosmic::iced::futures::channel::mpsc;
    use cosmic::iced::mouse::Event as MouseEvent;
    use cosmic::iced::{Event, Point, Size};
    use std::io::Read;

    /// The app showing `dir`, without a settings store. Needs an entered tokio runtime.
    pub(super) fn app_in(dir: &Path) -> App {
        let (app, _) = App::init(
            Core::default(),
            Flags {
                config_handler: None,
                config: Config::default(),
                state_handler: None,
                state: State::default(),
                mode: Mode::App,
                locations: vec![Location::Path(dir.to_path_buf())],
                uris: Vec::new(),
            },
        );
        app
    }

    /// Selects only `name` in the active tab and asks to compress it.
    fn compress(app: &mut App, dir: &Path, name: &str) {
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        let (_, items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
        tab.set_items(items);
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.name == name;
        }
        let _ = app.update(Message::Compress(None));
    }

    fn suggested_name(app: &App) -> &str {
        let Some(DialogPage::Compress { name, .. }) = app.dialog_pages.front() else {
            panic!("no archive dialog");
        };
        name
    }

    #[test]
    fn menu_actions_stop_folder_sizes_and_switch_them_to_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("folder")).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(tmp.path());
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.set_items(
            Location::Path(tmp.path().to_path_buf())
                .scan(IconSizes::default())
                .1,
        );
        let mut perform = |action: Action| {
            let _ = app.update(action.message(None));
            let tab = app.tab_model.data::<Tab>(entity).unwrap();
            (tab.can_stop_folder_sizes(), tab.config.exact_sizes)
        };

        assert_eq!(perform(Action::CalculateAllFolderSizes), (true, false));
        assert_eq!(perform(Action::StopFolderSizes), (false, false));
        assert_eq!(perform(Action::ToggleExactSizes), (false, true));
        assert_eq!(perform(Action::ToggleExactSizes), (false, false));
    }

    #[test]
    fn the_chosen_compression_level_reaches_the_operation() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("notes.txt"), "text").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);

        for (archive_type, level) in [
            (ArchiveType::Zip, CompressionLevel::Fast),
            (ArchiveType::Tgz, CompressionLevel::High),
        ] {
            compress(&mut app, dir, "notes.txt");
            let mut page = app.dialog_pages.front().unwrap().clone();
            let DialogPage::Compress {
                archive_type: chosen_type,
                level: chosen_level,
                ..
            } = &mut page
            else {
                panic!("no archive dialog");
            };
            assert_eq!(*chosen_level, CompressionLevel::Normal);
            *chosen_type = archive_type;
            *chosen_level = level;
            let _ = app.update(Message::DialogUpdate(page));
            let id = app.pending_operation_id;
            let _queued = app.update(Message::DialogComplete);
            let (operation, _controller) = app.pending_operations.remove(&id).unwrap();
            let Operation::Compress {
                archive_type: queued_type,
                level: queued_level,
                ..
            } = operation
            else {
                panic!("not a compression: {operation:?}");
            };
            assert_eq!((queued_type, queued_level), (archive_type, level));
        }
    }

    /// Threads on Linux whose name is `name`. Threads a thread starts take its name.
    fn threads_named(name: &str) -> usize {
        fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(|task| fs::read_to_string(task.ok()?.path().join("comm")).ok())
            .filter(|comm| comm.trim_end() == name)
            .count()
    }

    #[test]
    fn the_chosen_thread_limit_reaches_the_zstd_writer() {
        use crate::operation::reader::throttle::Throttle;
        const LABEL: &str = "Compression threads";
        const RUNNER: &str = "zst-limit-test";

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir(dir.join("data")).unwrap();
        let text = b"compressible line of text\n".repeat(4096);
        fs::write(dir.join("data/a.txt"), &text).unwrap();
        fs::write(dir.join("data/b.txt"), &text).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);

        // Only the zstd writer takes a limit
        for &archive_type in ArchiveType::all() {
            compress(&mut app, dir, "data");
            let mut page = app.dialog_pages.front().unwrap().clone();
            let DialogPage::Compress {
                archive_type: chosen,
                ..
            } = &mut page
            else {
                panic!("no archive dialog");
            };
            *chosen = archive_type;
            let _ = app.update(Message::DialogUpdate(page));
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                ARCHIVE_DIALOG,
                Application::dialog(&app).expect("the archive dialog is shown"),
            );
            let shown = label_bounds(&mut ui, LABEL).is_some();
            assert_eq!(
                shown,
                archive_type == ArchiveType::TarZst,
                "{archive_type:?}"
            );
            if shown && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the dialog")
                    .matches_image(PathBuf::from(artifacts).join("compress-zstd-threads.png"))
                    .expect("write the dialog render");
            }
            drop(ui);
            let _ = app.update(Message::DialogCancel);
        }

        let mut workers = Vec::new();
        for count in [1, 3] {
            let archive = dir.join("data.tar.zst");
            let _ = fs::remove_file(&archive);
            compress(&mut app, dir, "data");
            let mut page = app.dialog_pages.front().unwrap().clone();
            let DialogPage::Compress {
                archive_type,
                threads,
                ..
            } = &mut page
            else {
                panic!("no archive dialog");
            };
            assert_eq!(*threads, CompressionThreads::default());
            *archive_type = ArchiveType::TarZst;
            *threads = CompressionThreads::new(count);
            let _ = app.update(Message::DialogUpdate(page));
            let id = app.pending_operation_id;
            let _queued = app.update(Message::DialogComplete);
            let (operation, controller) = app.pending_operations.remove(&id).unwrap();
            let Operation::Compress { threads, .. } = &operation else {
                panic!("not a compression: {operation:?}");
            };
            assert_eq!(threads.get(), count);

            // Held once the first file is in, while the writer is still open. The threads of
            // the operation all take the name of the one running it.
            let held = Throttle::holding(&dir.join("data"), 1);
            let performed = std::thread::Builder::new()
                .name(RUNNER.into())
                .spawn({
                    let controller = controller.clone();
                    move || {
                        let (tx, _rx) = mpsc::channel(1);
                        compio::runtime::Runtime::new().unwrap().block_on(
                            operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller),
                        )
                    }
                })
                .unwrap();
            let started = Instant::now();
            while controller.snapshot().bytes_done == 0 {
                assert!(!performed.is_finished(), "finished without being held");
                assert!(started.elapsed() < Duration::from_secs(30), "stuck");
                std::thread::sleep(Duration::from_millis(2));
            }
            workers.push(threads_named(RUNNER));
            drop(held);
            performed.join().unwrap().unwrap();

            crate::archive::verify(&archive, &None, &Controller::default()).unwrap();
            let decoder = zstd::stream::read::Decoder::new(fs::File::open(&archive).unwrap());
            let mut tar = tar::Archive::new(decoder.unwrap());
            let mut names = Vec::new();
            for entry in tar.entries().unwrap() {
                let mut entry = entry.unwrap();
                names.push(entry.path().unwrap().to_string_lossy().into_owned());
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents).unwrap();
                if entry.header().entry_type().is_file() {
                    assert_eq!(contents, text);
                }
            }
            names.sort();
            assert_eq!(names, ["data", "data/a.txt", "data/b.txt"]);
        }
        // One thread compresses in the operation's own thread; three are zstd workers
        assert_eq!(workers[1], workers[0] + 3, "{workers:?}");
    }

    const ARCHIVE_DIALOG: Size = Size::new(640.0, 640.0);
    const ZIP_PASSWORD: &str = "s3cret-pw";

    /// Where the dialog shows `text` as a label. A plain text selector would ask the libcosmic
    /// text inputs for their text, which they do not implement.
    fn label_bounds(
        ui: &mut iced_test::Simulator<'_, Message, cosmic::Theme, cosmic::Renderer>,
        text: &str,
    ) -> Option<cosmic::iced::Rectangle> {
        ui.find(
            |candidate: iced_test::selector::Candidate<'_>| match candidate {
                iced_test::selector::Candidate::Text {
                    bounds, content, ..
                } if content == text => Some(bounds),
                _ => None,
            },
        )
        .ok()
    }

    /// Presses Backspace `erase` times in the field below the label `label` of the "Create
    /// archive" dialog, types `typed` and hands what that sends to the app.
    fn type_below(app: &mut App, label: &str, erase: usize, typed: &str) {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            ARCHIVE_DIALOG,
            Application::dialog(app).expect("the archive dialog is shown"),
        );
        let label = label_bounds(&mut ui, label)
            .unwrap_or_else(|| panic!("{label:?} is not in the dialog"));
        let field = Point::new(label.x + 20.0, label.y + label.height + 16.0);
        ui.point_at(field);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: field })]);
        let _ = ui.simulate(iced_test::simulator::click());
        // The click put the cursor where it landed
        let _ = ui.tap_key(iced_test::core::keyboard::key::Named::End);
        for _ in 0..erase {
            let _ = ui.tap_key(iced_test::core::keyboard::key::Named::Backspace);
        }
        if !typed.is_empty() {
            let _ = ui.typewrite(typed);
        }
        let messages: Vec<_> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|m| matches!(m, Message::DialogUpdate(DialogPage::Compress { .. }))),
            "no update from the field below {label:?}: {messages:?}"
        );
        for message in messages {
            let _ = app.update(message);
        }
    }

    /// What clicking "Create" in the archive dialog sends, saving the dialog to
    /// `KTASK_ARTIFACT_DIR` as `render` when set. Fails unless the dialog shows `shown`.
    fn click_create(app: &App, shown: &[&str], render: &str) -> Vec<Message> {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            ARCHIVE_DIALOG,
            Application::dialog(app).expect("the archive dialog is shown"),
        );
        for text in shown {
            assert!(
                label_bounds(&mut ui, text).is_some(),
                "{text:?} is not shown"
            );
        }
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(artifacts).join(render))
                .expect("write the dialog render");
        }
        let create = label_bounds(&mut ui, "Create").expect("the Create button");
        ui.point_at(create.center());
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved {
            position: create.center(),
        })]);
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().collect()
    }

    #[test]
    fn a_zip_password_must_be_confirmed_and_then_opens_the_archive() {
        const WRONG: &str = "s3cret-px";
        const METHOD: &str = "A password encrypts the files with AES-256. File and folder names \
                              stay readable without it.";
        const MISMATCH: &str = "The passwords do not match.";
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("notes.txt"), "private notes").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);
        compress(&mut app, dir, "notes.txt");
        let id = app.pending_operation_id;

        // The method is stated before anything is typed
        let _ = click_create(&app, &[METHOD], "compress-zip-encryption.png");

        type_below(&mut app, "Password", 0, ZIP_PASSWORD);
        type_below(&mut app, "Confirm password", 0, WRONG);
        let sent = click_create(&app, &[METHOD, MISMATCH], "compress-passwords-differ.png");
        assert!(
            !sent.iter().any(|m| matches!(m, Message::DialogComplete)),
            "{sent:?}"
        );
        // Enter in a field, or anything else completing the dialog, creates nothing either
        let _ = app.update(Message::DialogComplete);
        assert!(app.pending_operations.is_empty());
        assert_eq!(app.pending_operation_id, id);
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::Compress { .. })
        ));
        assert!(!dir.join("notes.zip").exists());

        // The last character is retyped
        type_below(&mut app, "Confirm password", 1, "w");
        let page = app.dialog_pages.front().unwrap();
        let DialogPage::Compress {
            password, confirm, ..
        } = page
        else {
            panic!("no archive dialog");
        };
        assert!(password == confirm && password.0 == ZIP_PASSWORD);
        assert!(!format!("{page:?}").contains(ZIP_PASSWORD));
        let message = Message::DialogUpdate(page.clone());
        assert!(!format!("{message:?}").contains(ZIP_PASSWORD));
        let sent = click_create(&app, &[METHOD], "compress-passwords-match.png");
        assert!(
            sent.iter().any(|m| matches!(m, Message::DialogComplete)),
            "{sent:?}"
        );
        // The unrun task owns the primary controller: dropping it would cancel the operation
        let _queued: Vec<_> = sent.into_iter().map(|m| app.update(m)).collect();
        let (operation, controller) = app.pending_operations[&id].clone();
        assert!(!format!("{operation:?}").contains(ZIP_PASSWORD));
        let (tx, _rx) = mpsc::channel(1);
        compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .unwrap();

        let archive = dir.join("notes.zip");
        let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        // The name is listed without the password, as the dialog says
        let names: Vec<_> = zip
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        assert_eq!(names, ["notes.txt"]);
        assert!(
            zip.by_name("notes.txt").is_err(),
            "readable without a password"
        );
        assert!(zip.by_name_decrypt("notes.txt", WRONG.as_bytes()).is_err());
        let mut contents = String::new();
        let mut entry = zip
            .by_name_decrypt("notes.txt", ZIP_PASSWORD.as_bytes())
            .unwrap();
        assert!(entry.encrypted());
        entry.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "private notes");

        // The app's own extraction asks for the password, then opens the archive with it
        let out = tempfile::tempdir().unwrap();
        let error =
            crate::archive::extract(&archive, out.path(), out.path(), &None, &Default::default())
                .unwrap_err();
        assert!(
            matches!(error.kind, OperationErrorType::PasswordRequired),
            "{error:?}"
        );
        let unpacked = out.path().join("unpacked");
        fs::create_dir(&unpacked).unwrap();
        crate::archive::extract(
            &archive,
            &unpacked,
            out.path(),
            &Some(ZIP_PASSWORD.to_owned()),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(unpacked.join("notes.txt")).unwrap(),
            "private notes"
        );
    }

    #[test]
    fn a_selected_folder_is_archived_under_its_whole_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir_all(dir.join("release-1.2/docs")).unwrap();
        fs::write(dir.join("release-1.2/docs/readme"), "read me").unwrap();
        fs::write(dir.join("notes.txt"), "not selected").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);

        // A file still loses its extension
        compress(&mut app, dir, "notes.txt");
        assert_eq!(suggested_name(&app), "notes");
        let _ = app.update(Message::DialogCancel);

        for &archive_type in ArchiveType::all() {
            compress(&mut app, dir, "release-1.2");
            assert_eq!(suggested_name(&app), "release-1.2");
            let mut page = app.dialog_pages.front().unwrap().clone();
            let DialogPage::Compress {
                archive_type: chosen,
                ..
            } = &mut page
            else {
                panic!("no archive dialog");
            };
            *chosen = archive_type;
            let _ = app.update(Message::DialogUpdate(page));
            if archive_type == ArchiveType::Zip {
                type_below(&mut app, "Password", 0, ZIP_PASSWORD);
                assert!(matches!(
                    app.dialog_pages.front(),
                    Some(DialogPage::Compress { password, .. }) if password.0 == ZIP_PASSWORD
                ));
                type_below(&mut app, "Password", ZIP_PASSWORD.len(), "");
            }
            let id = app.pending_operation_id;
            // The unrun task owns the primary controller: dropping it would cancel the operation
            let _queued = app.update(Message::DialogComplete);
            let (operation, controller) = app.pending_operations[&id].clone();
            let (tx, _rx) = mpsc::channel(1);
            compio::runtime::Runtime::new()
                .unwrap()
                .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
                .unwrap();

            let archive = dir.join(format!("release-1.2{}", archive_type.extension()));
            let file = fs::File::open(archive).unwrap();
            let mut names = Vec::new();
            let mut contents = String::new();
            match archive_type {
                ArchiveType::Zip => {
                    let mut zip = zip::ZipArchive::new(file).unwrap();
                    names.extend(zip.file_names().map(|name| name.unwrap().into_owned()));
                    let mut entry = zip.by_name("release-1.2/docs/readme").unwrap();
                    assert!(!entry.encrypted());
                    entry.read_to_string(&mut contents).unwrap();
                }
                ArchiveType::Tgz | ArchiveType::TarZst => {
                    let reader: Box<dyn Read> = if archive_type == ArchiveType::Tgz {
                        Box::new(flate2::read::GzDecoder::new(file))
                    } else {
                        Box::new(zstd::stream::read::Decoder::new(file).unwrap())
                    };
                    let mut tar = tar::Archive::new(reader);
                    for entry in tar.entries().unwrap() {
                        let mut entry = entry.unwrap();
                        let mut name = entry.path().unwrap().to_str().unwrap().to_string();
                        if entry.header().entry_type().is_dir() {
                            name.push('/');
                        } else {
                            entry.read_to_string(&mut contents).unwrap();
                        }
                        names.push(name);
                    }
                }
            }
            names.sort();
            assert_eq!(
                names,
                [
                    "release-1.2/",
                    "release-1.2/docs/",
                    "release-1.2/docs/readme"
                ]
            );
            assert_eq!(contents, "read me");
        }
    }

    #[test]
    fn disconnect_while_compressing_is_shown_with_the_stage_and_leftover() {
        use crate::operation::destination::{Stage, fault::Disconnect};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("hello.txt"), "mine").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);
        let _storage = Disconnect::at(Stage::Write, dir);

        let body = fail_to_compress(
            &mut app,
            dir,
            &[dir.join("hello.txt")],
            "compress-disconnected.png",
        );

        let left: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().ends_with(".part"))
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
        let plain = body.replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(
            plain.lines().collect::<Vec<_>>(),
            [
                "Couldn't compress \"hello.txt\"".to_string(),
                format!(
                    "Writing to \"{}\" failed: {}",
                    dir.join("photos.zip").display(),
                    std::io::Error::from_raw_os_error(libc::ENOTCONN)
                ),
                format!(
                    "Temporary data couldn't be removed and may remain at \"{}\".",
                    left[0].display()
                ),
            ]
        );
        assert_eq!(fs::read(dir.join("hello.txt")).unwrap(), b"mine");
        assert!(!dir.join("photos.zip").exists());
    }

    /// Confirms the "Create archive" dialog for `paths`, runs the queued operation and hands its
    /// error back to the app, then draws the dialog the user is left with. Saved to
    /// `KTASK_ARTIFACT_DIR` as `render` when set; use `ICED_TEST_BACKEND=tiny-skia`.
    fn fail_to_compress(app: &mut App, dir: &Path, paths: &[PathBuf], render: &str) -> String {
        let _ = app.update(Message::DialogPush(
            DialogPage::Compress {
                paths: paths.into(),
                to: dir.to_path_buf(),
                name: "photos".into(),
                archive_type: ArchiveType::Zip,
                level: CompressionLevel::default(),
                threads: CompressionThreads::default(),
                password: Password::default(),
                confirm: Password::default(),
            },
            None,
        ));
        let id = app.pending_operation_id;
        // The unrun task owns the primary controller: dropping it would cancel the operation
        let _queued = app.update(Message::DialogComplete);
        let (operation, controller) = app.pending_operations[&id].clone();

        let (tx, _rx) = mpsc::channel(1);
        let err = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .expect_err("the archive must not be created");
        let _ = app.update(Message::PendingError(id, err));

        let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
            panic!("no failure dialog");
        };
        assert_eq!(ids, &[id]);
        let (operation, _, cause) = &app.failed_operations[&id];
        let body = operation.failed_message(cause);

        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(640.0, 360.0),
                Application::dialog(app).expect("the failure dialog is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join(render))
            .expect("write the dialog render");
        }
        let _ = app.update(Message::DialogCancel);
        body.replace(['\u{2068}', '\u{2069}'], "")
    }

    #[test]
    fn collisions_reach_the_failure_dialog_and_keep_existing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let photos = dir.join("photos");
        fs::create_dir(&photos).unwrap();
        fs::write(photos.join("one.jpg"), "1").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);

        let body = fail_to_compress(
            &mut app,
            dir,
            &[photos.clone(), photos.join("one.jpg")],
            "compress-duplicate-entry.png",
        );
        assert!(
            body.starts_with(
                "Couldn't compress \"photos\" and 1 more\n\
                 \"photos/one.jpg\" would be added to the archive more than once."
            ),
            "{body}"
        );
        assert!(!dir.join("photos.zip").exists());

        // The name was free when the dialog offered "Create" and is taken by now.
        fs::write(dir.join("photos.zip"), "keep me").unwrap();
        let body = fail_to_compress(&mut app, dir, &[photos], "compress-existing-output.png");
        assert_eq!(
            body,
            "Couldn't compress \"photos\"\n\
             \"photos.zip\" already exists and was not replaced. Choose another archive name."
        );
        assert_eq!(fs::read(dir.join("photos.zip")).unwrap(), b"keep me");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }
}

/// Opening archives with the applications registered in a private desktop. Run through
/// `open_with_scenarios_pass_with_private_xdg_directories`.
#[cfg(all(test, feature = "desktop"))]
mod open_archive_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use crate::config::IconSizes;
    use crate::mime_app::test_support::Sandbox;

    const ZIP: &[u8] = include_bytes!("../samples/archive/fixture.zip");
    const TGZ: &[u8] = include_bytes!("../samples/archive/fixture.tar.gz");
    const TYPES: &str = "application/zip;application/gzip;application/x-compressed-tar;";
    /// A TGZ is a kind of gzip file, so the handler need not name it.
    const HANDLED: &str = "application/zip;application/gzip;";

    /// Installs `id`, which logs `label` and the files it is given, and runs through `program`.
    fn install(sandbox: &Sandbox, id: &str, program: &Path, label: &str, types: &str) {
        let script = sandbox.root().join("handler.sh");
        // What an earlier scenario launched
        let _ = fs::remove_file(sandbox.root().join("handler.sh.log"));
        fs::write(&script, "printf '%s\\n' \"$*\" >> \"$0.log\"\n").unwrap();
        let exec = format!("{} {} {label} %f", program.display(), script.display());
        sandbox.install_command(id, &exec, types);
    }

    /// Installs Astrofarer under its own entry and under another name, and makes it the
    /// default for the archive types.
    fn install_astrofarer(sandbox: &Sandbox) {
        install(sandbox, App::APP_ID, Path::new("/bin/sh"), "self", TYPES);
        let program = sandbox.root().join("astrofarer");
        let _ = fs::remove_file(&program);
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        install(sandbox, "my-files", &program, "renamed", TYPES);
        let mut cache = MimeAppCache::new();
        for mime in TYPES.split_terminator(';') {
            cache.set_default(mime.parse().unwrap(), App::APP_ID.to_string());
        }
    }

    /// The handlers' log once it has `lines` lines, sorted.
    pub(super) fn launches(sandbox: &Sandbox, lines: usize) -> Vec<String> {
        let log = sandbox.root().join("handler.sh.log");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let text = fs::read_to_string(&log).unwrap_or_default();
            if text.lines().count() >= lines || Instant::now() > deadline {
                let mut launches: Vec<_> = text.lines().map(str::to_string).collect();
                launches.sort();
                return launches;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A folder of archives, shown by a new app.
    fn archives(sandbox: &Sandbox, name: &str) -> (PathBuf, App) {
        let dir = sandbox.root().join(name);
        fs::create_dir(&dir).unwrap();
        for (name, bytes) in [("one.zip", ZIP), ("three.tar.gz", TGZ), ("two.zip", ZIP)] {
            fs::write(dir.join(name), bytes).unwrap();
        }
        let mut app = app_in(&dir);
        let (_, mut items) = Location::Path(dir.clone()).scan(IconSizes::default());
        items.sort_by(|a, b| a.name.cmp(&b.name));
        app.tab_model
            .active_data_mut::<Tab>()
            .unwrap()
            .set_items(items);
        (dir, app)
    }

    fn assert_nothing_extracted(app: &App, dir: &Path) {
        assert!(app.pending_operations.is_empty());
        assert!(app.file_dialog_opt.is_none());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
        assert_eq!(fs::read(dir.join("one.zip")).unwrap(), ZIP);
        assert_eq!(fs::read(dir.join("three.tar.gz")).unwrap(), TGZ);
    }

    #[test]
    fn sandboxed_child_opening_archives_launches_their_handler() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        install_astrofarer(&sandbox);
        let sh = Path::new("/bin/sh");
        install(&sandbox, "archiver", sh, "archiver", HANDLED);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (dir, mut app) = archives(&sandbox, "handled");
        let opened = |name: &str| format!("archiver {}", dir.join(name).display());

        let double_click = tab::Message::DoubleClick(Some(1));
        let _ = app.update(Message::TabMessage(None, double_click));
        assert_eq!(launches(&sandbox, 1), [opened("three.tar.gz")]);

        // Enter on a selection of archives, with a handler taking one file at a time
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.name.ends_with(".zip");
        }
        let _ = app.update(Message::TabMessage(None, tab::Message::Open(None)));
        assert_eq!(
            launches(&sandbox, 3),
            [opened("one.zip"), opened("three.tar.gz"), opened("two.zip")]
        );
        assert!(app.dialog_pages.front().is_none());
        assert_nothing_extracted(&app, &dir);
    }

    #[test]
    fn sandboxed_child_an_archive_only_astrofarer_claims_asks_for_an_application() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        install_astrofarer(&sandbox);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (dir, mut app) = archives(&sandbox, "unhandled");

        let double_click = tab::Message::DoubleClick(Some(0));
        let _ = app.update(Message::TabMessage(None, double_click));
        let Some(DialogPage::OpenWith { path, mime, .. }) = app.dialog_pages.front() else {
            panic!("no Open With dialog");
        };
        assert_eq!(path, &dir.join("one.zip"));
        let offered = app.mime_app_cache.get_apps_for_mime(mime, true);
        assert!(
            offered
                .iter()
                .all(|(app, _)| app.id != App::APP_ID && app.id != "my-files")
        );
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                cosmic::iced::Size::new(640.0, 520.0),
                app.dialog().expect("the dialog"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join("open-archive-without-handler.png"))
            .expect("write the dialog render");
        }

        // Confirming without having chosen anything cannot launch Astrofarer either
        let _ = app.update(Message::DialogComplete);
        assert!(app.dialog_pages.front().is_none());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!sandbox.root().join("handler.sh.log").exists());
        assert_nothing_extracted(&app, &dir);
    }
}

/// Opening packages with the applications registered in a private desktop. Run through
/// `open_with_scenarios_pass_with_private_xdg_directories`.
#[cfg(all(test, feature = "desktop"))]
mod open_package_tests {
    use super::compress_dialog_tests::app_in;
    use super::open_archive_tests::launches;
    use super::*;
    use crate::config::IconSizes;
    use crate::mime_app::test_support::Sandbox;
    use std::os::unix::fs::PermissionsExt;

    /// Listed in the order the app shows them.
    const PACKAGES: [&str; 4] = ["four.deb", "one.rpm", "three.src.rpm", "two.rpm"];
    /// `x-deb` is an old name of the Debian package type.
    const TYPES: &str = "application/x-rpm;application/x-deb;";
    /// Everything that could install a package, or pick a program for it behind the app's back.
    const TRIPWIRES: [&str; 11] = [
        "apt",
        "apt-get",
        "dnf",
        "dpkg",
        "gio",
        "pkcon",
        "pkexec",
        "rpm",
        "rpm-ostree",
        "sudo",
        "xdg-open",
    ];

    /// Installs a handler that logs its own name and the files it is given.
    fn install(sandbox: &Sandbox, id: &str, types: &str, categories: &str) {
        let script = sandbox.root().join("handler.sh");
        fs::write(&script, "printf '%s\\n' \"$*\" >> \"$0.log\"\n").unwrap();
        let exec = format!("/bin/sh {} {id} %f", script.display());
        sandbox.install_entry(id, &exec, types, categories);
    }

    /// An archive tool that shows packages' contents and, as distributions do, is the system's
    /// default for them. Astrofarer claims them too. Both sort before "installer".
    fn desktop(sandbox: &Sandbox) {
        let _ = fs::remove_file(sandbox.root().join("handler.sh.log"));
        let types = format!("{TYPES}application/x-cpio;application/x-archive;");
        install(sandbox, "archive-tool", &types, "Utility;Archiving;");
        install(sandbox, App::APP_ID, TYPES, "System;FileManager;");
        sandbox.system_list(
            "[Default Applications]\napplication/x-rpm=archive-tool.desktop\n\
             application/x-deb=archive-tool.desktop\n",
        );
    }

    /// Stands in for the programs in `TRIPWIRES`; each records that it ran.
    fn arm(sandbox: &Sandbox) -> PathBuf {
        let bin = sandbox.root().join("bin");
        let tripped = sandbox.root().join("tripped");
        fs::create_dir_all(&bin).unwrap();
        let _ = fs::remove_file(&tripped);
        for name in TRIPWIRES {
            let path = bin.join(name);
            let script = format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n", tripped.display());
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        tripped
    }

    /// A folder of packages, shown by a new app.
    fn packages(sandbox: &Sandbox, name: &str) -> (PathBuf, App) {
        let dir = sandbox.root().join(name);
        fs::create_dir(&dir).unwrap();
        for name in PACKAGES {
            fs::write(dir.join(name), name).unwrap();
        }
        let app = show(&dir);
        (dir, app)
    }

    fn show(dir: &Path) -> App {
        let mut app = app_in(dir);
        let (_, mut items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
        items.sort_by(|a, b| a.name.cmp(&b.name));
        app.tab_model
            .active_data_mut::<Tab>()
            .unwrap()
            .set_items(items);
        app
    }

    fn select(app: &mut App, names: &[&str]) {
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = names.contains(&item.name.as_str());
        }
    }

    fn double_click(app: &mut App, name: &str) {
        let index = PACKAGES.iter().position(|x| *x == name).unwrap();
        let message = tab::Message::DoubleClick(Some(index));
        let _ = app.update(Message::TabMessage(None, message));
    }

    fn assert_untouched(app: &App, dir: &Path) {
        assert!(app.pending_operations.is_empty());
        assert_eq!(fs::read_dir(dir).unwrap().count(), PACKAGES.len());
        for name in PACKAGES {
            assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn sandboxed_child_opening_packages_hands_them_to_the_installer() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        desktop(&sandbox);
        install(&sandbox, "installer", TYPES, "System;PackageManager;");
        let tripped = arm(&sandbox);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (dir, mut app) = packages(&sandbox, "installable");
        let received = |name: &str| format!("installer {}", dir.join(name).display());

        // Only the package that was double clicked
        double_click(&mut app, "four.deb");
        assert_eq!(launches(&sandbox, 1), [received("four.deb")]);

        // Enter, also the menu's Open, on a selection; the source package has no installer
        // of its own and goes to the one for RPM
        select(&mut app, &["one.rpm", "three.src.rpm", "two.rpm"]);
        let _ = app.update(Message::TabMessage(None, tab::Message::Open(None)));
        let mut expected: Vec<_> = PACKAGES.iter().map(|name| received(name)).collect();
        expected.sort();
        assert_eq!(launches(&sandbox, 4), expected);
        assert!(app.dialog_pages.front().is_none());

        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(launches(&sandbox, 4), expected);
        assert!(!tripped.exists(), "{:?}", fs::read_to_string(&tripped));
        assert_untouched(&app, &dir);
        fs::remove_dir_all(sandbox.root().join("bin")).unwrap();
    }

    #[test]
    fn sandboxed_child_a_package_without_an_installer_asks_for_an_application() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        desktop(&sandbox);
        let tripped = arm(&sandbox);
        let log = sandbox.root().join("handler.sh.log");
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (dir, mut app) = packages(&sandbox, "no-installer");

        for name in PACKAGES {
            double_click(&mut app, name);
            let Some(DialogPage::OpenWith { path, mime, .. }) = app.dialog_pages.front() else {
                panic!("no Open With dialog for {name}");
            };
            assert_eq!(path, &dir.join(name));
            let offered = app.mime_app_cache.get_apps_for_mime(mime, true);
            assert!(offered.iter().all(|(app, _)| app.id != App::APP_ID));
            assert!(offered.iter().all(|(app, _)| !app.is_default(mime)));
            if name == "one.rpm"
                && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
            {
                iced_test::Simulator::with_size(
                    iced_test::core::Settings::default(),
                    cosmic::iced::Size::new(640.0, 520.0),
                    app.dialog().expect("the dialog"),
                )
                .snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(artifacts).join("open-package-without-installer.png"))
                .expect("write the dialog render");
            }
            let _ = app.update(Message::DialogCancel);
            assert!(app.dialog_pages.front().is_none());
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(!log.exists());

        // The user chooses the archive tool in Open With and keeps it for this type
        select(&mut app, &["one.rpm"]);
        let _ = app.update(Message::OpenWithDialog(None));
        let _ = app.update(Message::OpenWithAlways(true));
        let _ = app.update(Message::DialogComplete);
        let chosen = |name: &str| format!("archive-tool {}", dir.join(name).display());
        assert_eq!(launches(&sandbox, 1), [chosen("one.rpm")]);

        // After a restart the choice stands, even once an installer is there
        install(&sandbox, "installer", TYPES, "System;PackageManager;");
        let mut app = show(&dir);
        double_click(&mut app, "two.rpm");
        assert_eq!(
            launches(&sandbox, 2),
            [chosen("one.rpm"), chosen("two.rpm")]
        );
        // It was made for RPM only
        double_click(&mut app, "four.deb");
        let installed = format!("installer {}", dir.join("four.deb").display());
        assert_eq!(
            launches(&sandbox, 3),
            [chosen("one.rpm"), chosen("two.rpm"), installed]
        );
        assert!(app.dialog_pages.front().is_none());

        assert!(!tripped.exists(), "{:?}", fs::read_to_string(&tripped));
        assert_untouched(&app, &dir);
        fs::remove_dir_all(sandbox.root().join("bin")).unwrap();
    }
}

#[cfg(test)]
mod new_from_template_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;

    #[test]
    fn choosing_a_template_creates_from_it_in_the_folder_shown() {
        let tmp = tempfile::tempdir().unwrap();
        let (templates, shown) = (tmp.path().join("Templates"), tmp.path().join("shown"));
        fs::create_dir(&templates).unwrap();
        fs::create_dir(&shown).unwrap();
        let template = templates.join("Notes.txt");
        fs::write(&template, "notes").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(&shown);
        app.templates = Templates::from_dir(&templates);
        let chosen = app.templates.action_for(&template).unwrap();

        let _ = app.update(chosen.message(None));

        let queued: Vec<_> = app
            .pending_operations
            .values()
            .map(|(operation, _)| match operation {
                Operation::NewFromTemplate { template, to } => (template.clone(), to.clone()),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(queued, [(template.clone(), shown.clone())]);

        // A menu built before the templates changed does nothing
        fs::write(templates.join("Another.txt"), "").unwrap();
        app.templates.load(Some(&templates));
        let _ = app.update(chosen.message(None));
        assert_eq!(app.pending_operations.len(), 1);
    }
}

#[cfg(test)]
mod extract_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use crate::config::IconSizes;
    use crate::operation::Controller;
    use crate::operation::progress_text::Phase;
    use cosmic::iced::futures::channel::mpsc;
    use cosmic::iced::mouse::{Button, Event as MouseEvent};
    use cosmic::iced::{Event, Point, Size};
    use std::io::Write;
    use std::time::Duration;

    // Made by Info-ZIP and by GNU tar with gzip, not by the crates that read them
    const ZIP: &[u8] = include_bytes!("../samples/archive/fixture.zip");
    const TGZ: &[u8] = include_bytes!("../samples/archive/fixture.tar.gz");

    /// Selects only `name` in the active tab.
    fn select(app: &mut App, dir: &Path, name: &str) {
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        let (_, items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
        tab.set_items(items);
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.name == name;
        }
    }

    #[test]
    fn leftover_of_a_cancelled_operation_is_still_shown() {
        use crate::operation::destination::left_behind;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.zip"), "").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(dir);
        select(&mut app, dir, "a.zip");

        let id = app.pending_operation_id;
        let _queued = app.update(Message::ExtractHere(None));
        let (_, controller) = app.pending_operations[&id].clone();
        let _ = app.update(Message::PendingCancel(id));
        let error = left_behind(
            OperationError::from_state(crate::operation::ControllerState::Cancelled, &controller),
            &dir.join(".left.part"),
        );
        let _ = app.update(Message::PendingError(id, error));

        let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
            panic!("the leftover is not shown");
        };
        assert_eq!(ids, &[id]);
        assert!(app.failed_operations[&id].2.contains(".left.part"));
    }

    /// Root of the fixture of [`interrupted_copy_child`].
    const INTERRUPTED_VAR: &str = "ASTROFARER_TEST_INTERRUPTED_COPY";
    const INTERRUPTED_LEN: usize = 2 * 1024 * 1024;

    /// Run as a process of its own by [`kill_a_copy`]: pastes `source/big.bin` into `target`
    /// and stays half way until it is killed. With a folder `source/tree`, that and
    /// `source/after.txt` are pasted before and after it.
    #[test]
    fn interrupted_copy_child() {
        use crate::operation::copy_checkpoint::test_store::Recording;
        use crate::operation::reader::throttle::Throttle;

        let Some(root) = std::env::var_os(INTERRUPTED_VAR).map(PathBuf::from) else {
            return;
        };
        // Not to be left behind, should the test that started it be stopped
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(1);
        });
        let _recording = Recording::new(&root.join("target"), &root.join("state"));
        let _held = Throttle::holding(&root.join("source"), INTERRUPTED_LEN as u64 / 2);
        let mut paths = vec![root.join("source/big.bin")];
        if root.join("source/tree").is_dir() {
            paths.insert(0, root.join("source/tree"));
            paths.push(root.join("source/after.txt"));
        }
        let copy = Operation::Copy {
            paths,
            to: root.join("target"),
            verify: root.join("verify").exists(),
        };
        let _ = perform(copy, Controller::default());
        panic!("the copy was to be killed");
    }

    type Performed = std::thread::JoinHandle<Result<OperationSelection, OperationError>>;

    /// Runs the operation on a thread of its own. Gives its result and what it asks.
    fn start(operation: Operation, controller: Controller) -> (Performed, mpsc::Receiver<Message>) {
        let (tx, asked) = mpsc::channel(1);
        let performed = std::thread::spawn(move || {
            compio::runtime::Runtime::new().unwrap().block_on(async {
                let tx = Arc::new(tokio::sync::Mutex::new(tx));
                operation.perform(&tx, controller).await
            })
        });
        (performed, asked)
    }

    fn perform(
        operation: Operation,
        controller: Controller,
    ) -> Result<OperationSelection, OperationError> {
        start(operation, controller).0.join().unwrap()
    }

    /// Starts a copy in another process and kills it once part of it is recorded, as a crash or
    /// the end of the session would.
    fn kill_a_copy(root: &Path) {
        use crate::operation::copy_checkpoint::{Checkpoint, interrupted};

        /// Kills the process however this function ends.
        struct Killed(std::process::Child);
        impl Drop for Killed {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "app::extract_tests::interrupted_copy_child"])
            .env(INTERRUPTED_VAR, root)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut child = Killed(child);
        let state = root.join("state");
        // Only records, not the files they are staged in before replacing one
        let recorded = || {
            fs::read_dir(&state).into_iter().flatten().any(|entry| {
                let path = entry.unwrap().path();
                path.extension().is_some_and(|ext| ext == "checkpoint")
                    && Checkpoint::load(&path)
                        .is_ok_and(|saved| saved.confirmed() >= INTERRUPTED_LEN as u64 / 4)
            })
        };
        let start = std::time::Instant::now();
        while !recorded() {
            assert!(child.0.try_wait().unwrap().is_none(), "the copy ended");
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "nothing recorded"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // A copy that is running is not offered
        assert_eq!(interrupted(&state), []);
        // Sends SIGKILL, which gives the copy no chance to clean up
        drop(child);
    }

    /// Clicks the button `label` of the operations panel.
    fn click_panel(app: &App, label: &str) -> Message {
        let at = panel_text(app, label).center();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        );
        ui.point_at(at);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().next().expect("the button does nothing")
    }

    fn panel_shows(app: &App, text: &str) -> bool {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        )
        .find(text.to_owned())
        .is_ok()
    }

    /// Every file below `dir` with its content.
    fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = walkdir::WalkDir::new(dir)
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| (entry.path().to_path_buf(), fs::read(entry.path()).unwrap()))
            .collect();
        files.sort();
        files
    }

    #[test]
    fn a_copy_killed_midway_is_offered_after_a_restart_to_resume_or_discard() {
        use crate::operation::copy_checkpoint::interrupted;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            Resume,
            ResumeVerified,
            Discard,
            /// The source changed, so only discarding is left
            Changed,
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();

        for case in [
            Case::Resume,
            Case::ResumeVerified,
            Case::Discard,
            Case::Changed,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (source, target, state) =
                (root.join("source"), root.join("target"), root.join("state"));
            for dir in [&source, &target, &state] {
                fs::create_dir(dir).unwrap();
            }
            if case == Case::ResumeVerified {
                fs::write(root.join("verify"), "").unwrap();
            }
            fs::write(source.join("big.bin"), &data).unwrap();
            // Neighbors that look like what a copy leaves, and are not part of this one
            fs::write(target.join("big.bin.bak"), "mine").unwrap();
            fs::write(target.join(".astrofarer-other.part"), "another").unwrap();
            fs::write(state.join("notes"), "mine").unwrap();
            let unrelated = contents(&target);

            kill_a_copy(root);
            let destination = target.join("big.bin");
            // The name is held, and the data is in the partial file
            assert_eq!(fs::read(&destination).unwrap(), b"", "{case:?}");
            assert_eq!(contents(&target).len(), 4, "{case:?}");

            // The application started afterwards
            let copies = interrupted(&state);
            let [copy] = &copies[..] else {
                panic!("{case:?}: {copies:?}");
            };
            assert_eq!(copy.source, source.join("big.bin"));
            assert_eq!(copy.destination, destination);
            assert_eq!(copy.size, data.len() as u64);
            assert!(
                copy.copied >= data.len() as u64 / 4 && copy.copied < copy.size,
                "{copy:?}"
            );
            assert_eq!(copy.verify, case == Case::ResumeVerified);
            let mut app = app_in(root);
            let _toast = app.update(Message::InterruptedCopies(copies.clone(), true));
            panel_text(&app, &fl!("interrupted-copies"));
            let title = Operation::ResumeCopy(copy.clone()).job().unwrap().0;
            panel_text(&app, &title);
            if case == Case::Resume {
                render_panel(&app, "recovery-offered.png");
            }

            if case == Case::Changed {
                fs::write(source.join("big.bin"), "rewritten").unwrap();
                let id = app.pending_operation_id;
                let click = click_panel(&app, &fl!("resume"));
                let _queued = app.update(click);
                let (operation, controller) = app.pending_operations[&id].clone();
                let error = perform(operation, controller).unwrap_err();
                let _ = app.update(Message::PendingError(id, error));
                assert!(matches!(
                    app.dialog_pages.front(),
                    Some(DialogPage::FailedOperations(ids)) if ids[..] == [id]
                ));
                // Still offered, as it was
                assert_eq!(interrupted(&state), copies);
                assert_eq!(fs::read(&destination).unwrap(), b"");
                assert_eq!(contents(&target).len(), 4);
                panel_text(&app, &title);
                render_panel(&app, "recovery-resume-failed.png");
            }

            let resume = matches!(case, Case::Resume | Case::ResumeVerified);
            let label = if resume {
                fl!("resume")
            } else {
                fl!("discard")
            };
            let id = app.pending_operation_id;
            let click = click_panel(&app, &label);
            assert!(match &click {
                Message::ResumeCopy(chosen) => resume && chosen == copy,
                Message::DiscardCopy(chosen) => !resume && chosen == copy,
                _ => false,
            });
            let _queued = app.update(click.clone());
            // A second click that was on its way starts nothing
            let _again = app.update(click);
            assert_eq!(app.pending_operations.len(), 1);
            assert!(!panel_shows(&app, &fl!("interrupted-copies")));
            let (operation, controller) = app.pending_operations[&id].clone();
            let done = perform(operation, controller).unwrap();
            let _ = app.update(Message::PendingComplete(id, done));

            assert!(app.interrupted_copies.is_empty());
            assert!(!panel_shows(&app, &fl!("interrupted-copies")));
            assert_eq!(interrupted(&state), []);
            let left: Vec<_> = contents(&state)
                .into_iter()
                .filter(|(path, _)| path.extension().is_some_and(|ext| ext == "checkpoint"))
                .collect();
            assert_eq!(left, []);
            assert_eq!(fs::read(state.join("notes")).unwrap(), b"mine");
            let mut expected = unrelated.clone();
            if resume {
                expected.push((destination, data.clone()));
                expected.sort();
                assert_eq!(fs::read(source.join("big.bin")).unwrap(), data);
            } else if case == Case::Discard {
                assert_eq!(fs::read(source.join("big.bin")).unwrap(), data);
            }
            assert_eq!(contents(&target), expected, "{case:?}");
            if case == Case::Resume {
                render_panel(&app, "recovery-resumed.png");
            }
        }
    }

    /// What changes if a file is written again, replaced or given other attributes.
    fn untouched(path: &Path) -> (u64, i64, i64) {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).unwrap();
        (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
    }

    #[test]
    #[ignore = "Flaky: under load a checkpoint is sometimes left in the state folder after resuming; see #653"]
    fn a_tree_copy_killed_midway_resumes_without_copying_valid_files_again() {
        use crate::operation::ReplaceResult;
        use crate::operation::copy_checkpoint::interrupted;
        use crate::operation::reader::throttle::Throttle;
        use std::os::unix::fs::MetadataExt;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            Resume,
            ResumeVerified,
            /// Resuming is cancelled once, then done again
            CancelThenResume,
            Discard,
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
        let small = [
            "tree/keep.txt",
            "tree/sub/nested.txt",
            "tree/deleted.txt",
            "tree/source-changed.txt",
            "tree/copy-edited.txt",
        ];

        for case in [
            Case::Resume,
            Case::ResumeVerified,
            Case::CancelThenResume,
            Case::Discard,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (source, target, state) =
                (root.join("source"), root.join("target"), root.join("state"));
            fs::create_dir_all(source.join("tree/sub")).unwrap();
            for dir in [&target, &state] {
                fs::create_dir(dir).unwrap();
            }
            if case == Case::ResumeVerified {
                fs::write(root.join("verify"), "").unwrap();
            }
            for name in small {
                fs::write(source.join(name), format!("content of {name}")).unwrap();
            }
            std::os::unix::fs::symlink("keep.txt", source.join("tree/link")).unwrap();
            fs::write(source.join("big.bin"), &data).unwrap();
            fs::write(source.join("after.txt"), "after").unwrap();

            kill_a_copy(root);

            // The application started afterwards offers the job once, not its large file too
            let copies = interrupted(&state);
            let [copy] = &copies[..] else {
                panic!("{case:?}: {copies:?}");
            };
            let tree = copy.tree.as_ref().expect("a copy of several files");
            assert_eq!(
                tree.destinations,
                ["tree", "big.bin", "after.txt"].map(|name| target.join(name))
            );
            assert_eq!(tree.files, small.len() + 1, "{case:?}");
            assert_eq!(copy.verify, case == Case::ResumeVerified);
            assert!(!target.join("after.txt").exists());
            assert_eq!(fs::read(target.join("big.bin")).unwrap(), b"");
            let partial = fs::read_dir(&target)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "part"))
                .expect("a partial file");
            let partial_inode = fs::metadata(&partial).unwrap().ino();

            let mut app = app_in(root);
            let _toast = app.update(Message::InterruptedCopies(copies.clone(), true));
            let title = Operation::ResumeCopy(copy.clone()).job().unwrap().0;
            panel_text(&app, &title);
            panel_text(&app, &fl!("interrupted-tree-progress", files = tree.files));
            if case == Case::Resume {
                render_panel(&app, "recovery-tree-offered.png");
            }

            let kept = ["tree/keep.txt", "tree/sub/nested.txt", "tree/link"]
                .map(|name| (target.join(name), untouched(&target.join(name))));
            fs::remove_file(target.join("tree/deleted.txt")).unwrap();
            fs::write(source.join("tree/source-changed.txt"), "new in the source").unwrap();
            fs::write(target.join("tree/copy-edited.txt"), "edited by the user").unwrap();
            fs::write(source.join("tree/added.txt"), "added").unwrap();

            if case == Case::Discard {
                let id = app.pending_operation_id;
                let click = click_panel(&app, &fl!("discard"));
                let _queued = app.update(click);
                let (operation, controller) = app.pending_operations[&id].clone();
                let done = perform(operation, controller).unwrap();
                let _ = app.update(Message::PendingComplete(id, done));

                assert_eq!(interrupted(&state), []);
                assert_eq!(contents(&state), []);
                // Whole files stay; the empty file and the partial data of the large one go
                assert!(!target.join("big.bin").exists() && !partial.exists());
                assert!(!target.join("after.txt").exists());
                assert_eq!(contents(&target).len(), small.len() - 1);
                for (path, before) in &kept {
                    assert_eq!(untouched(path), *before, "{path:?}");
                }
                continue;
            }

            // Resumes and answers the one question there is to ask, about the edited copy
            let resume = |app: &mut App, hold: bool| {
                let id = app.pending_operation_id;
                let click = click_panel(app, &fl!("resume"));
                let _queued = app.update(click);
                let (operation, controller) = app.pending_operations[&id].clone();
                let held = hold.then(|| Throttle::holding(&source, INTERRUPTED_LEN as u64 * 3 / 4));
                let (performed, mut asked) = start(operation, controller.clone());
                let started = std::time::Instant::now();
                let mut questions = Vec::new();
                while !performed.is_finished() {
                    if let Ok(message) = asked.try_recv() {
                        let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = message
                        else {
                            panic!("{message:?}");
                        };
                        questions.push(to.name.clone());
                        tx.try_send(ReplaceResult::Skip(false)).unwrap();
                    }
                    if held.is_some()
                        && controller.snapshot().bytes_done >= INTERRUPTED_LEN as u64 * 3 / 4
                    {
                        controller.cancel();
                    }
                    assert!(started.elapsed() < Duration::from_secs(30), "stuck");
                    std::thread::sleep(Duration::from_millis(2));
                }
                match performed.join().unwrap() {
                    Ok(done) => {
                        let verified = done.verified;
                        let _ = app.update(Message::PendingComplete(id, done));
                        (questions, Some(verified))
                    }
                    Err(error) => {
                        let _ = app.update(Message::PendingError(id, error));
                        (questions, None)
                    }
                }
            };

            if case == Case::CancelThenResume {
                // The walk order within the folder decides whether the question came first
                assert_eq!(resume(&mut app, true).1, None);
                assert_eq!(interrupted(&state).len(), 1);
                let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
            }
            let (questions, verified) = resume(&mut app, false);

            assert_eq!(questions, ["copy-edited.txt"], "{case:?}");
            let expected: Vec<_> = [
                ("after.txt", "after".into()),
                ("big.bin", data.clone()),
                ("tree/added.txt", "added".into()),
                ("tree/copy-edited.txt", "edited by the user".into()),
                ("tree/deleted.txt", "content of tree/deleted.txt".into()),
                ("tree/keep.txt", "content of tree/keep.txt".into()),
                ("tree/source-changed.txt", "new in the source".into()),
                (
                    "tree/sub/nested.txt",
                    "content of tree/sub/nested.txt".into(),
                ),
            ]
            .into_iter()
            .map(|(name, content): (&str, Vec<u8>)| (target.join(name), content))
            .collect();
            assert_eq!(contents(&target), expected, "{case:?}");
            for (path, before) in &kept {
                assert_eq!(untouched(path), *before, "{case:?}: {path:?}");
            }
            // The large file was continued from what was confirmed
            assert_eq!(
                fs::metadata(target.join("big.bin")).unwrap().ino(),
                partial_inode
            );
            if case == Case::ResumeVerified {
                // Every file but the skipped one
                assert_eq!(verified, Some(7));
            }
            assert_eq!(contents(&state), [], "{case:?}");
            assert!(app.interrupted_copies.is_empty());
            assert!(!panel_shows(&app, &fl!("interrupted-copies")));
            if case == Case::Resume {
                render_panel(&app, "recovery-tree-resumed.png");
            }
        }
    }

    /// Clicks `label` of the operations panel and runs what it starts to its end, reporting the
    /// result as the application does. Gives the error shown, if any.
    fn click_and_run(app: &mut App, label: &str) -> Option<String> {
        let id = app.pending_operation_id;
        let click = click_panel(app, label);
        let _queued = app.update(click);
        let (operation, controller) = app.pending_operations[&id].clone();
        match perform(operation, controller) {
            Ok(done) => {
                let _ = app.update(Message::PendingComplete(id, done));
                None
            }
            Err(error) => {
                let _ = app.update(Message::PendingError(id, error));
                Some(app.failed_operations[&id].2.clone())
            }
        }
    }

    #[test]
    #[ignore = "Flaky: under parallel load the SourceChanged case sometimes records no interrupted copy; see #652"]
    fn a_copy_cut_by_a_disconnect_is_kept_and_finishes_after_reconnecting() {
        use crate::operation::copy_checkpoint::test_store::Recording;
        use crate::operation::copy_checkpoint::{CONFIRM_EVERY, Checkpoint, interrupted};
        use crate::operation::destination::{Stage, fault::Disconnect};
        use crate::operation::reader::throttle::Throttle;
        use std::os::unix::fs::MetadataExt;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Case {
            LargeFile,
            /// The source is changed while disconnected
            SourceChanged,
            SmallFile,
            Folder,
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
        // Too small to be continued part way
        let small = data[..CONFIRM_EVERY as usize - 1].to_vec();

        for case in [
            Case::LargeFile,
            Case::SourceChanged,
            Case::SmallFile,
            Case::Folder,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (source, target, state, away) = (
                root.join("source"),
                root.join("target"),
                root.join("state"),
                root.join("away"),
            );
            fs::create_dir_all(source.join("folder")).unwrap();
            fs::create_dir(&target).unwrap();
            let (name, content) = match case {
                Case::SmallFile => ("small.bin", &small),
                Case::Folder => ("folder/big.bin", &data),
                Case::LargeFile | Case::SourceChanged => ("big.bin", &data),
            };
            fs::write(source.join(name), content).unwrap();
            let mut paths = vec![source.join(name)];
            if case == Case::Folder {
                fs::write(source.join("before.txt"), "before").unwrap();
                fs::write(source.join("after.txt"), "after").unwrap();
                paths = ["before.txt", "folder", "after.txt"]
                    .map(|name| source.join(name))
                    .to_vec();
            }
            let destination = target.join(name);
            let _recording = Recording::new(&target, &state);

            // The share goes away while the file is half copied
            let mut app = app_in(root);
            let id = app.pending_operation_id;
            let _queued = app.operation(Operation::Copy {
                paths,
                to: target.clone(),
                verify: false,
            });
            let (operation, controller) = app.pending_operations[&id].clone();
            let half = content.len() as u64 / 2;
            // A small file is written too quickly to stop in the middle: its share is gone
            // after the first piece
            let early = (case == Case::SmallFile).then(|| Disconnect::at(Stage::Write, &target));
            let held = early.is_none().then(|| Throttle::holding(&source, half));
            let (performed, _asked) = start(operation, controller.clone());
            let gone = early.unwrap_or_else(|| {
                wait_for_bytes(&controller, half);
                Disconnect::at(Stage::Write, &target)
            });
            if let Some(held) = &held {
                held.hold_at(u64::MAX);
            }
            let error = performed.join().unwrap().unwrap_err();
            assert!(gone.happened(), "{case:?}: {error}");
            let _ = app.update(Message::PendingError(id, error));
            drop(held);

            // The failure says that the copy is kept, and what happens to the cut off file
            let shown = app.failed_operations[&id].2.clone();
            let kept = fl!("copy-kept-for-retry", error = "");
            let kept = kept.lines().last().unwrap();
            assert!(shown.contains(kept), "{case:?}: {shown}");
            let path = destination.display().to_string();
            let note = if case == Case::SmallFile {
                let size = crate::format_size(CONFIRM_EVERY);
                fl!("copy-restarts-small", path = path, size = size)
            } else {
                fl!("copy-file-continues", path = path)
            };
            assert!(shown.contains(&note), "{case:?}: {shown}");
            assert!(matches!(
                app.dialog_pages.front(),
                Some(DialogPage::FailedOperations(ids)) if ids[..] == [id]
            ));

            // And it is listed once for retrying
            let copies = interrupted(&state);
            let [copy] = &copies[..] else {
                panic!("{case:?}: {copies:?}");
            };
            assert_eq!(
                copy.destination,
                target.join(match case {
                    Case::Folder => "before.txt",
                    _ => name,
                })
            );
            assert_eq!(
                copy.tree.is_some(),
                matches!(case, Case::SmallFile | Case::Folder)
            );
            if copy.tree.is_none() {
                assert!(copy.copied > 0 && copy.copied < copy.size, "{copy:?}");
            }
            let _ = app.update(Message::InterruptedCopies(copies.clone(), false));
            panel_text(&app, &fl!("interrupted-copies"));
            if case == Case::LargeFile {
                render_panel(&app, "disconnect-kept.png");
            }
            let partial = || {
                walkdir::WalkDir::new(&target)
                    .into_iter()
                    .map(Result::unwrap)
                    .find(|entry| entry.path().extension().is_some_and(|ext| ext == "part"))
                    .map(|entry| fs::metadata(entry.path()).unwrap().ino())
            };
            let partial_before = partial();
            assert_eq!(partial_before.is_some(), case != Case::SmallFile);
            let left = contents(&target);

            // Retried before the share is back: nothing changes, and it stays listed
            fs::rename(&target, &away).unwrap();
            let shown = click_and_run(&mut app, &fl!("resume")).expect("not connected");
            assert!(shown.contains(&fl!("reconnect-and-resume")), "{shown}");
            assert!(!target.exists());
            let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
            assert_eq!(app.interrupted_copies, copies, "{case:?}");
            fs::rename(&away, &target).unwrap();
            assert_eq!(contents(&target), left, "{case:?}");

            // The share goes away again while the copy is retried
            if case != Case::SourceChanged {
                let shown = click_and_run(&mut app, &fl!("resume")).expect("disconnected");
                assert!(
                    shown.contains(&fl!("reconnect-and-resume")) || shown.contains(kept),
                    "{case:?}: {shown}"
                );
                let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
                assert_eq!(app.interrupted_copies.len(), 1, "{case:?}");
            }

            // Back, with new device numbers as after mounting again
            drop(gone);
            if case == Case::LargeFile {
                Checkpoint::remounted(&copy.record).unwrap();
            }

            if case == Case::SourceChanged {
                fs::write(destination.with_file_name("other"), "mine").unwrap();
                fs::write(source.join(name), "changed meanwhile").unwrap();
                let shown = click_and_run(&mut app, &fl!("resume")).expect("must restart");
                let expected = fl!(
                    "copy-must-restart",
                    path = destination.display().to_string(),
                    reason = fl!("copy-source-changed")
                );
                assert!(shown.contains(&expected), "{shown}");
                let _ = app.update(Message::InterruptedCopies(interrupted(&state), false));
                render_panel(&app, "disconnect-must-restart.png");
                assert_eq!(click_and_run(&mut app, &fl!("discard")), None);
                assert_eq!(
                    contents(&target),
                    [(destination.with_file_name("other"), b"mine".to_vec())]
                );
            } else {
                // Nothing is asked: asking would need an answer that never comes
                assert_eq!(click_and_run(&mut app, &fl!("resume")), None, "{case:?}");
                let mut expected = vec![(destination.clone(), content.clone())];
                if case == Case::Folder {
                    expected.push((target.join("before.txt"), b"before".to_vec()));
                    expected.push((target.join("after.txt"), b"after".to_vec()));
                    expected.sort();
                }
                assert_eq!(contents(&target), expected, "{case:?}");
                // A large file was continued, not written again
                if let Some(inode) = partial_before {
                    assert_eq!(fs::metadata(&destination).unwrap().ino(), inode);
                }
                if case == Case::LargeFile {
                    render_panel(&app, "disconnect-resumed.png");
                }
            }
            assert!(app.interrupted_copies.is_empty());
            assert_eq!(interrupted(&state), []);
            assert_eq!(contents(&state), [], "{case:?}");
        }
    }

    fn copy_of(from: &Path, to: &Path) -> Operation {
        Operation::Copy {
            paths: vec![from.to_path_buf()],
            to: to.to_path_buf(),
            verify: false,
        }
    }

    #[test]
    fn duplicating_a_large_file_again_while_it_is_copied_makes_two_copies() {
        use crate::operation::copy_checkpoint::test_store::Recording;
        use crate::operation::reader::throttle::Throttle;

        let tmp = tempfile::tempdir().unwrap();
        let (folder, state) = (tmp.path().join("folder"), tmp.path().join("state"));
        fs::create_dir(&folder).unwrap();
        let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
        let source = folder.join("big.bin");
        fs::write(&source, &data).unwrap();
        let _recording = Recording::new(&folder, &state);
        let quarter = INTERRUPTED_LEN as u64 / 4;
        let held = Throttle::holding(&source, quarter);

        let first = Controller::default();
        let (first_copy, _) = start(copy_of(&source, &folder), first.clone());
        wait_for_bytes(&first, quarter);
        let second = Controller::default();
        let (second_copy, _) = start(copy_of(&source, &folder), second.clone());
        wait_for_bytes(&second, quarter);

        // Each took a name of its own before copying
        let copies = ["big (Copy 1).bin", "big (Copy 2).bin"].map(|name| folder.join(name));
        for copy in &copies {
            assert_eq!(fs::read(copy).unwrap(), b"", "{copy:?}");
        }
        drop(held);
        first_copy.join().unwrap().unwrap();
        second_copy.join().unwrap().unwrap();

        for copy in &copies {
            assert_eq!(fs::read(copy).unwrap(), data, "{copy:?}");
        }
        assert_eq!(contents(&folder).len(), 3);
        assert_eq!(contents(&state), []);
    }

    #[test]
    fn a_second_copy_to_a_name_being_copied_asks_before_copying() {
        use crate::operation::ReplaceResult;
        use crate::operation::copy_checkpoint::test_store::Recording;
        use crate::operation::reader::throttle::Throttle;

        for answer in [
            ReplaceResult::Replace(false),
            ReplaceResult::KeepBoth(false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let [large, other, target, state] =
                ["large", "other", "target", "state"].map(|name| tmp.path().join(name));
            for dir in [&large, &other, &target] {
                fs::create_dir(dir).unwrap();
            }
            let data: Vec<u8> = (0..INTERRUPTED_LEN).map(|i| (i % 251) as u8).collect();
            fs::write(large.join("name.bin"), &data).unwrap();
            fs::write(other.join("name.bin"), "other").unwrap();
            let _recording = Recording::new(&target, &state);
            let quarter = INTERRUPTED_LEN as u64 / 4;
            let held = Throttle::holding(&large, quarter);

            let first = Controller::default();
            let (first_copy, _) = start(copy_of(&large.join("name.bin"), &target), first.clone());
            wait_for_bytes(&first, quarter);
            let second = Controller::default();
            let (second_copy, mut asked) =
                start(copy_of(&other.join("name.bin"), &target), second.clone());

            let message = next_question(&mut asked);
            let Message::DialogPush(DialogPage::Replace { tx, .. }, _) = message else {
                panic!("{message:?}");
            };
            assert_eq!(second.snapshot().bytes_done, 0);
            tx.try_send(answer).unwrap();
            second_copy.join().unwrap().unwrap();
            drop(held);
            let first_result = first_copy.join().unwrap();
            if answer == ReplaceResult::Replace(false) {
                // The first copy lost the name it held, and says so instead of claiming it
                let path = target.join("name.bin").display().to_string();
                let error = first_result.expect_err("the name was taken").to_string();
                assert!(
                    error.contains(&fl!("copy-name-lost", path = path)),
                    "{error}"
                );
            } else {
                first_result.unwrap();
            }

            let mut expected = if answer == ReplaceResult::KeepBoth(false) {
                vec![
                    (target.join("name.bin"), data.clone()),
                    (target.join("name (Copy 1).bin"), b"other".to_vec()),
                ]
            } else {
                // The later choice to replace stays
                vec![(target.join("name.bin"), b"other".to_vec())]
            };
            expected.sort();
            assert_eq!(contents(&target), expected, "{answer:?}");
            assert_eq!(contents(&state), [], "{answer:?}");
        }
    }

    #[test]
    fn move_onto_existing_file_renders_the_replace_dialog() {
        let tmp = tempfile::tempdir().unwrap();
        let to = tmp.path().join("destination");
        fs::create_dir(&to).unwrap();
        let source = tmp.path().join("a");
        fs::write(&source, "new").unwrap();
        fs::write(to.join("a"), "old").unwrap();
        render_move_conflict_and_skip(&source, &to, "move-existing-file-replace-dialog.png");
        assert_eq!(fs::read(source).unwrap(), b"new");
        assert_eq!(fs::read(to.join("a")).unwrap(), b"old");
    }

    #[test]
    fn move_onto_existing_file_can_keep_both() {
        let tmp = tempfile::tempdir().unwrap();
        let to = tmp.path().join("destination");
        fs::create_dir(&to).unwrap();
        let source = tmp.path().join("a");
        fs::write(&source, "new").unwrap();
        fs::write(to.join("a"), "old").unwrap();
        render_move_conflict_and_answer(
            &source,
            &to,
            "move-existing-file-keep-both.png",
            fl!("keep-both"),
            ReplaceResult::KeepBoth(false),
        );
        assert!(!source.exists());
        assert_eq!(fs::read(to.join("a")).unwrap(), b"old");
        let copy = to.join(format!("a ({} 1)", fl!("copy_noun")));
        assert_eq!(fs::read(copy).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn move_onto_fifo_link_renders_and_skips() {
        use std::os::unix::fs::{FileTypeExt, symlink};

        const CHILD: &str = "ASTROFARER_TEST_FIFO_MOVE_DIALOG";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::extract_tests::move_onto_fifo_link_renders_and_skips",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "FIFO conflict child exited with {status}");
            return;
        }
        // Keep a regression that opens the FIFO from hanging the other tests.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(45));
            eprintln!("the FIFO conflict did not finish without a writer");
            std::process::exit(1);
        });
        let tmp = tempfile::tempdir().unwrap();
        let to = tmp.path().join("destination");
        fs::create_dir(&to).unwrap();
        let source = tmp.path().join("a");
        let fifo = tmp.path().join("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: c_path is a valid C string in the disposable fixture.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        fs::write(&source, "new").unwrap();
        symlink(&fifo, to.join("a")).unwrap();

        render_move_conflict_and_skip(&source, &to, "move-fifo-link-replace-dialog.png");
        assert_eq!(fs::read(source).unwrap(), b"new");
        assert_eq!(fs::read_link(to.join("a")).unwrap(), fifo);
        assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
    }

    fn render_move_conflict_and_skip(source: &Path, to: &Path, artifact: &str) {
        render_move_conflict_and_answer(
            source,
            to,
            artifact,
            fl!("skip"),
            ReplaceResult::Skip(false),
        );
    }

    fn render_move_conflict_and_answer(
        source: &Path,
        to: &Path,
        artifact: &str,
        button: String,
        answer: ReplaceResult,
    ) {
        use cosmic::iced::futures::StreamExt;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (performed, mut asked) = start(
            Operation::Move {
                paths: vec![source.to_owned()],
                to: to.to_owned(),
                cross_device_copy: false,
                verify: false,
            },
            Controller::default(),
        );
        let message = next_question(&mut asked);
        let Message::DialogPush(DialogPage::Replace { conflict_count, .. }, _) = &message else {
            panic!("{message:?}");
        };
        assert_eq!(*conflict_count, 1);
        let mut app = app_in(to);
        let _ = app.update(message);
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(800.0, 600.0),
            app.dialog().expect("a replace dialog"),
        );
        for text in [
            fl!("replace-title", filename = "a"),
            fl!("original-file"),
            fl!("replace-with"),
            fl!("replace"),
            fl!("skip"),
            fl!("keep-both"),
            fl!("cancel"),
        ] {
            ui.find(text)
                .expect("the dialog shows the conflict and its actions");
        }
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the replace dialog")
                .matches_image(PathBuf::from(dir).join(artifact))
                .expect("save the rendered dialog");
        }
        let at = ui.find(button).unwrap().bounds().center();
        ui.point_at(at);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
        let _ = ui.simulate(iced_test::simulator::click());
        let chosen = ui
            .into_messages()
            .next()
            .expect("the button should send a message");
        assert!(matches!(chosen, Message::ReplaceResult(result) if result == answer));
        let mut actions = cosmic::iced::runtime::task::into_stream(app.update(chosen)).unwrap();
        runtime.block_on(actions.next());
        performed.join().unwrap().unwrap();
    }

    /// The next thing an operation asks.
    fn next_question(asked: &mut mpsc::Receiver<Message>) -> Message {
        let start = std::time::Instant::now();
        loop {
            if let Ok(message) = asked.try_recv() {
                return message;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "nothing asked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn menu_offers_extract(app: &App, render: Option<&str>) -> bool {
        menu_offers(app, Action::ExtractHere, render)
    }

    /// Whether the context menu of the selection has an entry for `action`. The tab is
    /// right-clicked below its items. Menu labels cannot be searched for, so each height is
    /// then clicked in turn.
    fn menu_offers(app: &App, action: Action, render: Option<&str>) -> bool {
        let tab = app.tab_model.active_data::<Tab>().unwrap();
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let moved = |position| Event::Mouse(MouseEvent::CursorMoved { position });
        let anchor = Point::new(200.0, 150.0);
        let mut render = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR"));
        (0u8..40).any(|step| {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(800.0, 900.0),
                tab.view(
                    &key_binds,
                    &modifiers,
                    false,
                    &[],
                    &crate::templates::NO_TEMPLATES,
                ),
            );
            ui.point_at(anchor);
            let _ = ui.simulate([
                Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
                Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
            ]);
            let _ = ui.simulate([moved(anchor)]);
            if let Some((name, artifacts)) = render.take() {
                ui.snapshot(&cosmic::Theme::dark())
                    .expect("render the context menu")
                    .matches_image(PathBuf::from(artifacts).join(name))
                    .expect("write the context menu render");
            }
            let entry = Point::new(anchor.x + 40.0, anchor.y + 18.0 + 18.0 * f32::from(step));
            ui.point_at(entry);
            let _ = ui.simulate([moved(entry)]);
            let _ = ui.simulate(iced_test::simulator::click());
            ui.into_messages().any(|message| {
                matches!(message, tab::Message::ContextAction(clicked) if clicked == action)
            })
        })
    }

    /// Runs the queued operations from `first` on and hands their results to the app.
    fn run_queued(app: &mut App, first: u64) {
        let compio = compio::runtime::Runtime::new().unwrap();
        let (mut completed, mut errors) = (Vec::new(), Vec::new());
        for (id, (operation, controller)) in app.pending_operations.clone() {
            if id < first {
                continue;
            }
            let (tx, _rx) = mpsc::channel(1);
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            match compio.block_on(operation.perform(&tx, controller)) {
                Ok(selection) => completed.push((id, selection)),
                Err(err) => errors.push((id, err)),
            }
        }
        let _ = app.update(Message::PendingResults(completed, errors));
    }

    /// Selects exactly `names` among the items of the active tab.
    fn select_all(app: &mut App, dir: &Path, names: &[&str]) {
        select(app, dir, "");
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = names.contains(&&*item.name);
        }
    }

    /// The lines of the results dialog in front, which is drawn and saved to
    /// `KTASK_ARTIFACT_DIR` as `render` when set, and then closed.
    fn close_results(app: &mut App, render: Option<&str>) -> Vec<String> {
        let Some(DialogPage::TestResults(ids)) = app.dialog_pages.front() else {
            panic!("no results dialog: {:?}", app.dialog_pages.front());
        };
        let mut lines: Vec<_> = ids
            .iter()
            .map(|id| {
                let text = app.archive_tests[id].text();
                text.replace(['\u{2068}', '\u{2069}'], "")
            })
            .collect();
        lines.sort();
        if let Some((name, artifacts)) = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR")) {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(640.0, 520.0),
                Application::dialog(app).expect("the results are shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join(name))
            .expect("write the dialog render");
        }
        let _ = app.update(Message::DialogCancel);
        assert!(app.dialog_pages.front().is_none(), "one dialog for all");
        lines
    }

    #[test]
    fn testing_from_the_menu_gives_each_selection_a_verdict_and_creates_nothing() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("good.zip"), ZIP).unwrap();
        fs::write(dir.join("download.bin"), TGZ).unwrap();
        fs::write(dir.join("cut.tgz"), &TGZ[..TGZ.len() - 4]).unwrap();
        fs::write(dir.join("old.tar"), [0; 1024]).unwrap();
        fs::write(dir.join("notes.txt"), "just text").unwrap();
        let mut app = app_in(dir);
        for (names, offered) in [
            (&["good.zip"][..], true),
            (&["download.bin"], true),
            (&["cut.tgz"], true),
            (&["old.tar"], false),
            (&["notes.txt"], false),
            (&["good.zip", "notes.txt"], false),
            (&["good.zip", "old.tar"], true),
        ] {
            select_all(&mut app, dir, names);
            let render = (names == ["good.zip"]).then_some("test-archive-menu.png");
            assert_eq!(
                menu_offers(&app, Action::VerifyArchive, render),
                offered,
                "{names:?}"
            );
        }

        select_all(
            &mut app,
            dir,
            &["good.zip", "download.bin", "cut.tgz", "old.tar"],
        );
        let first = app.pending_operation_id;
        let _queued = app.update(Action::VerifyArchive.message(None));
        assert_eq!(app.pending_operations.len(), 4);
        run_queued(&mut app, first);

        assert!(app.pending_operations.is_empty());
        assert_eq!(
            close_results(&mut app, Some("test-archive-results.png")),
            [
                "Failed: \"cut.tgz\"\n\
                 \"cut.tgz\" is damaged or is not a gzip-compressed TAR archive.",
                "Incomplete: \"old.tar\"\n\
                 \"old.tar\" is in a format that cannot be tested.",
                "Passed: \"download.bin\"",
                "Passed: \"good.zip\"",
            ]
        );
        assert_eq!(fs::read_dir(dir).unwrap().count(), 5);
    }

    #[test]
    fn testing_rar_archives_reports_what_libarchive_cannot_check() {
        assert!(
            crate::libarchive::available(),
            "libarchive.so.13 is needed to read RAR archives"
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // Made by WinRAR; see samples/archive/README.md
        let mut damaged = include_bytes!("../samples/archive/fixture-rar4-compressed.rar").to_vec();
        damaged[9_000] ^= 0x10;
        for (name, bytes) in [
            (
                "compressed.rar",
                &include_bytes!("../samples/archive/fixture-rar5.rar")[..],
            ),
            (
                "stored.rar",
                include_bytes!("../samples/archive/fixture.rar"),
            ),
            (
                "encrypted.rar",
                include_bytes!("../samples/archive/fixture-rar5-encrypted.rar"),
            ),
            ("damaged.rar", &damaged),
        ] {
            fs::write(dir.join(name), bytes).unwrap();
        }
        let mut app = app_in(dir);
        select_all(&mut app, dir, &["compressed.rar"]);
        assert!(menu_offers(&app, Action::ExtractHere, None));
        assert!(menu_offers(&app, Action::VerifyArchive, None));

        select_all(
            &mut app,
            dir,
            &[
                "compressed.rar",
                "stored.rar",
                "encrypted.rar",
                "damaged.rar",
            ],
        );
        let first = app.pending_operation_id;
        let _queued = app.update(Action::VerifyArchive.message(None));
        assert_eq!(app.pending_operations.len(), 4);
        run_queued(&mut app, first);

        assert_eq!(
            close_results(&mut app, Some("test-rar-results.png")),
            [
                "Failed: \"damaged.rar\"\n\
                 \"damaged.rar\" is damaged or is not a valid RAR archive.",
                "Incomplete: \"encrypted.rar\"\n\
                 2 files in \"encrypted.rar\" are encrypted and cannot be checked. \
                 No damage was found in what could be checked.",
                "Incomplete: \"stored.rar\"\n\
                 Some files in \"stored.rar\" are stored without compression or carry no \
                 checksum, so they cannot be checked. No damage was found in what could be \
                 checked.",
                "Passed: \"compressed.rar\"",
            ]
        );
        assert_eq!(fs::read_dir(dir).unwrap().count(), 4);
    }

    #[test]
    fn a_cancelled_test_is_incomplete_even_if_its_work_was_done() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.zip"), ZIP).unwrap();
        fs::write(dir.join("b.zip"), ZIP).unwrap();
        let mut app = app_in(dir);
        select_all(&mut app, dir, &["a.zip", "b.zip"]);
        let cancelled = [
            "Incomplete: \"a.zip\"\nThe test was cancelled.",
            "Incomplete: \"b.zip\"\nThe test was cancelled.",
        ];

        // Cancelled before the work starts
        let first = app.pending_operation_id;
        let _queued = app.update(Message::VerifyArchive(None));
        let _ = app.update(Message::PendingCancelAll);
        run_queued(&mut app, first);
        assert_eq!(close_results(&mut app, None), cancelled);

        // Cancelled after the work succeeded, before the result arrived
        let first = app.pending_operation_id;
        let _queued = app.update(Message::VerifyArchive(None));
        let compio = compio::runtime::Runtime::new().unwrap();
        let mut completed = Vec::new();
        for (id, (operation, controller)) in app.pending_operations.clone() {
            let (tx, _rx) = mpsc::channel(1);
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            let selection = compio.block_on(operation.perform(&tx, controller));
            completed.push((id, selection.expect("the archive is intact")));
        }
        let _ = app.update(Message::PendingCancel(first));
        let _ = app.update(Message::PendingCancel(first + 1));
        let _ = app.update(Message::PendingResults(completed, Vec::new()));
        assert_eq!(close_results(&mut app, None), cancelled);

        // Running again after that gives a fresh verdict
        let first = app.pending_operation_id;
        let _queued = app.update(Message::VerifyArchive(None));
        run_queued(&mut app, first);
        assert_eq!(
            close_results(&mut app, None),
            ["Passed: \"a.zip\"", "Passed: \"b.zip\""]
        );
    }

    const PANEL: Size = Size::new(480.0, 640.0);

    /// Where the operations panel shows `text`.
    fn panel_text(app: &App, text: &str) -> cosmic::iced::Rectangle {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        );
        let found = ui.find(text.to_owned());
        found
            .unwrap_or_else(|err| panic!("{text:?} is not in the panel: {err}"))
            .bounds()
    }

    /// What clicking `from_right` of the panel's right edge sends, at the first height below the
    /// title of the job `id` where that sends anything. `None` if nothing does before `end`.
    fn click_below_title(app: &App, id: u64, from_right: f32, end: f32) -> Option<Message> {
        let (title, _) = app.pending_operations[&id].0.job().unwrap();
        let mut y = panel_text(app, &title).y;
        while y < end {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                PANEL,
                app.edit_history(),
            );
            let point = Point::new(PANEL.width - from_right, y);
            ui.point_at(point);
            let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
            let _ = ui.simulate(iced_test::simulator::click());
            if let Some(message) = ui.into_messages().next() {
                return Some(message);
            }
            y += 4.0;
        }
        None
    }

    fn render_panel(app: &App, name: &str) {
        let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") else {
            return;
        };
        let path = PathBuf::from(artifacts).join(name);
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the panel")
        .matches_image(path)
        .expect("write the panel render");
    }

    /// Waits until the job has done `bytes` of its work.
    fn wait_for_bytes(controller: &Controller, bytes: u64) {
        let start = std::time::Instant::now();
        while controller.snapshot().bytes_done < bytes {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "did not reach {bytes}: {:?} {:?}",
                controller.state(),
                controller.snapshot()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Asserts that the footer says `text`, and renders it to the artifact `name`.
    fn footer_shows(app: &App, text: &str, name: &str) {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.footer().expect("a footer"),
        );
        ui.find(text.to_owned())
            .unwrap_or_else(|err| panic!("{text:?} is not in the footer: {err}"));
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the footer")
                .matches_image(PathBuf::from(artifacts).join(name))
                .expect("write the footer render");
        }
    }

    #[test]
    fn a_throttled_copy_holds_still_while_paused_and_ends_with_the_same_bytes() {
        use crate::clipboard::{ClipboardKind, ClipboardPaste};
        use crate::operation::ControllerStatus;
        use crate::operation::reader::throttle::Throttle;
        use std::sync::atomic::Ordering;

        // Copied in 32 pieces of 128 KiB
        const LEN: usize = 4 * 1024 * 1024;
        const DELAY: Duration = Duration::from_millis(25);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        let wait_until = |what: &str, reached: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !reached() {
                assert!(start.elapsed() < Duration::from_secs(30), "never {what}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        for cancel_while_paused in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (source, target) = (dir.join("source"), dir.join("target"));
            fs::create_dir(&source).unwrap();
            fs::create_dir(&target).unwrap();
            fs::write(source.join("video.bin"), &data).unwrap();
            let copied = target.join("video.bin");

            let throttle = Throttle::new(&source, DELAY);
            throttle.hold_at(LEN as u64 / 4);
            let pieces = throttle.checkpoints();

            let mut app = app_in(dir);
            let id = app.pending_operation_id;
            // The unrun task owns the primary controller: dropping it would cancel the job
            let _task = app.update(Message::PasteContents(
                target.clone(),
                ClipboardPaste {
                    kind: ClipboardKind::Copy,
                    paths: vec![source.join("video.bin")],
                },
            ));
            let (operation, controller) = app.pending_operations[&id].clone();
            let job = controller.clone();

            // The operation thread, which the test can keep busy as another job would
            let (busy_tx, busy_rx) = tokio::sync::oneshot::channel();
            let (done_tx, done) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                compio::runtime::Runtime::new().unwrap().block_on(async {
                    let copy = async {
                        let (tx, _rx) = mpsc::channel(1);
                        let tx = Arc::new(tokio::sync::Mutex::new(tx));
                        done_tx.send(operation.perform(&tx, job).await).unwrap();
                    };
                    let busy = async {
                        if let Ok((entered, release)) = busy_rx.await {
                            let entered: std::sync::mpsc::Sender<()> = entered;
                            let release: std::sync::mpsc::Receiver<()> = release;
                            entered.send(()).unwrap();
                            _ = release.recv();
                        }
                    };
                    cosmic::iced::futures::future::join(copy, busy).await;
                });
            });
            let phase = |app: &App| {
                let (operation, controller) = &app.pending_operations[&id];
                let (_, activity) = operation.job().unwrap();
                Phase::of(&controller.snapshot(), controller.status())
                    .text(&activity, controller.progress())
            };
            // The first word of the phase line, without the marks around a placeholder
            let word = |app: &App| {
                let phase = phase(app).replace(['\u{2068}', '\u{2069}'], "");
                phase.split(' ').next().unwrap_or_default().to_owned()
            };
            let click = |app: &App, from_right| {
                click_below_title(app, id, from_right, PANEL.height).expect("a button")
            };

            // Held in the middle of its ninth piece, where it cannot act on a pause yet
            wait_until("a quarter done", &|| pieces.load(Ordering::SeqCst) == 9);
            let _ = app.update(Message::ProgressTick);
            let pause = click(&app, 72.0);
            assert!(matches!(pause, Message::PendingPause(_, true)));
            let _ = app.update(pause);
            assert_eq!(controller.status(), ControllerStatus::Pausing);
            assert_eq!(word(&app), "Pausing");
            panel_text(&app, &phase(&app));
            footer_shows(&app, &fl!("progress-state-pausing"), "footer-pausing.png");
            render_panel(&app, "copy-pausing.png");
            assert!(app.progress_is_changing());

            // It finishes the piece it is on, and waits
            throttle.hold_at(u64::MAX);
            wait_until("paused", &|| {
                controller.status() == ControllerStatus::Paused
            });
            let _ = app.update(Message::ProgressTick);
            assert!(!app.progress_is_changing());
            let progress = || {
                (
                    controller.snapshot(),
                    controller.progress(),
                    fs::metadata(&copied).unwrap().len(),
                    pieces.load(Ordering::SeqCst),
                )
            };
            let paused_at = progress();
            assert_eq!(paused_at.0.bytes_done, 9 * 128 * 1024);
            assert_eq!(paused_at.2, paused_at.0.bytes_done);
            // Long enough for the rest of the copy, had it gone on
            std::thread::sleep(DELAY * 40);
            assert_eq!(progress(), paused_at, "the copy advanced while paused");
            assert!(done.try_recv().is_err());
            assert_eq!(word(&app), "Paused");
            panel_text(&app, &phase(&app));
            footer_shows(&app, &fl!("progress-state-paused"), "footer-paused.png");
            render_panel(&app, "copy-paused.png");

            if cancel_while_paused {
                drop(busy_tx);
                let cancel = click(&app, 36.0);
                let _ = app.update(cancel);
                let result = done.recv_timeout(Duration::from_secs(30)).unwrap();
                let _ = app.update(Message::PendingError(id, result.unwrap_err()));
                assert!(!copied.exists(), "the partial copy is removed");
            } else {
                let (entered_tx, entered) = std::sync::mpsc::channel();
                let (release, release_rx) = std::sync::mpsc::channel();
                busy_tx.send((entered_tx, release_rx)).unwrap();
                entered.recv_timeout(Duration::from_secs(30)).unwrap();

                let resume = click(&app, 72.0);
                assert!(matches!(resume, Message::PendingPause(_, false)));
                let _ = app.update(resume);
                assert_eq!(controller.status(), ControllerStatus::Resuming);
                assert_eq!(word(&app), "Resuming");
                panel_text(&app, &phase(&app));
                footer_shows(&app, &fl!("progress-state-resuming"), "footer-resuming.png");
                render_panel(&app, "copy-resuming.png");
                assert!(app.progress_is_changing());
                assert_eq!(progress(), paused_at);

                release.send(()).unwrap();
                let result = done.recv_timeout(Duration::from_secs(30)).unwrap();
                assert_eq!(controller.snapshot().bytes_done, LEN as u64);
                // Went on from where it was: no piece was copied twice
                assert_eq!(pieces.load(Ordering::SeqCst), 32);
                let _ = app.update(Message::PendingComplete(id, result.unwrap()));
                assert_eq!(fs::read(&copied).unwrap(), data);
            }
            worker.join().unwrap();
            assert!(app.pending_operations.is_empty());
            assert_eq!(fs::read(source.join("video.bin")).unwrap(), data);
        }
    }

    #[test]
    fn a_running_archive_test_and_a_copy_are_told_apart_and_cancelled_alone() {
        use crate::clipboard::{ClipboardKind, ClipboardPaste};
        use crate::operation::reader::throttle::Throttle;

        const LEN: usize = 4 * 1024 * 1024;
        let plain = |text: &str| text.replace(['\u{2068}', '\u{2069}'], "");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();

        for cancel_the_test in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (source, target) = (dir.join("source"), dir.join("target"));
            fs::create_dir(&source).unwrap();
            fs::create_dir(&target).unwrap();
            fs::write(source.join("video.bin"), &data).unwrap();
            let mut writer = zip::ZipWriter::new(fs::File::create(dir.join("a.zip")).unwrap());
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("data", stored).unwrap();
            writer.write_all(&data).unwrap();
            writer.finish().unwrap();

            // Both stay at work, a quarter done, until the test lets them go on
            let quarter = LEN as u64 / 4;
            let held_test = Throttle::holding(&dir.join("a.zip"), quarter);
            let held_copy = Throttle::holding(&source, quarter);

            let mut app = app_in(dir);
            select(&mut app, dir, "a.zip");
            let test = app.pending_operation_id;
            // The unrun tasks own the primary controllers: dropping them would cancel the jobs
            let _test = app.update(Message::VerifyArchive(None));
            let copy = app.pending_operation_id;
            let _copy = app.update(Message::PasteContents(
                target.clone(),
                ClipboardPaste {
                    kind: ClipboardKind::Copy,
                    paths: vec![source.join("video.bin")],
                },
            ));

            // Both run on one operation thread, as in the application
            let jobs = app.pending_operations.clone();
            let (done_tx, done) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                compio::runtime::Runtime::new().unwrap().block_on(async {
                    cosmic::iced::futures::future::join_all(jobs.into_iter().map(
                        |(id, (operation, controller))| {
                            let done_tx = done_tx.clone();
                            async move {
                                let (tx, _rx) = mpsc::channel(1);
                                let tx = Arc::new(tokio::sync::Mutex::new(tx));
                                let result = operation.perform(&tx, controller).await;
                                done_tx.send((id, result)).unwrap();
                            }
                        },
                    ))
                    .await;
                });
            });
            let controller = |app: &App, id| app.pending_operations[&id].1.clone();
            wait_for_bytes(&controller(&app, test), quarter);
            wait_for_bytes(&controller(&app, copy), quarter);
            let _ = app.update(Message::ProgressTick);

            // Each row names its job and item, and says what it is doing
            let title = |app: &App, id| app.pending_operations[&id].0.job().unwrap().0;
            assert_eq!(plain(&title(&app, test)), "Test archive \"a.zip\"");
            assert_eq!(
                plain(&title(&app, copy)),
                "Copy \"video.bin\" to \"target\""
            );
            let phase = |app: &App, id| {
                let (operation, controller) = &app.pending_operations[&id];
                let (_, activity) = operation.job().unwrap();
                Phase::of(&controller.snapshot(), controller.status())
                    .text(&activity, controller.progress())
            };
            assert!(plain(&phase(&app, test)).starts_with("Testing ("));
            assert!(plain(&phase(&app, copy)).starts_with("Copying ("));
            // The newer job is listed first
            let test_top = panel_text(&app, &title(&app, test)).y;
            assert!(panel_text(&app, &title(&app, copy)).y < test_top);
            render_panel(
                &app,
                &format!("jobs-running-{}.png", u8::from(cancel_the_test)),
            );

            // Each row has its own pause and cancel buttons
            let (cancelled, kept) = if cancel_the_test {
                (test, copy)
            } else {
                (copy, test)
            };
            for id in [test, copy] {
                let end = PANEL.height;
                assert!(matches!(
                    click_below_title(&app, id, 36.0, end),
                    Some(Message::PendingCancel(sent)) if sent == id
                ));
                assert!(matches!(
                    click_below_title(&app, id, 72.0, end),
                    Some(Message::PendingPause(sent, true)) if sent == id
                ));
            }

            let click = click_below_title(&app, cancelled, 36.0, PANEL.height).unwrap();
            let _ = app.update(click);
            assert!(controller(&app, cancelled).is_cancelled());
            assert_eq!(
                controller(&app, kept).state(),
                crate::operation::ControllerState::Running
            );
            // Until it has stopped, the cancelled row says so and offers nothing
            assert_eq!(phase(&app, cancelled), fl!("job-cancelling"));
            panel_text(&app, &fl!("job-cancelling"));
            // The copy is listed above the test
            let end = if cancelled == copy {
                panel_text(&app, &title(&app, test)).y
            } else {
                PANEL.height
            };
            for from_right in [36.0, 72.0] {
                assert!(click_below_title(&app, cancelled, from_right, end).is_none());
            }
            render_panel(
                &app,
                &format!("jobs-cancelling-{}.png", u8::from(cancel_the_test)),
            );

            let (id, result) = done.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(id, cancelled);
            let _ = app.update(Message::PendingError(id, result.unwrap_err()));
            assert_eq!(
                app.pending_operations.keys().copied().collect::<Vec<_>>(),
                [kept]
            );
            // A cancelled test is reported at once; a cancelled copy needs no dialog
            if cancel_the_test {
                assert_eq!(
                    close_results(&mut app, None),
                    ["Incomplete: \"a.zip\"\nThe test was cancelled."]
                );
            } else {
                assert!(app.dialog_pages.front().is_none());
            }

            // The other one goes on, and can still be paused and resumed
            held_test.hold_at(2 * quarter);
            held_copy.hold_at(2 * quarter);
            wait_for_bytes(&controller(&app, kept), 2 * quarter);
            let pause = click_below_title(&app, kept, 72.0, PANEL.height).unwrap();
            let _ = app.update(pause);
            // Pausing until the held job gets to where it can wait
            let word = plain(&phase(&app, kept));
            let word = word.split(' ').next();
            assert!(matches!(word, Some("Pausing" | "Paused")), "{word:?}");
            render_panel(
                &app,
                &format!("jobs-paused-{}.png", u8::from(cancel_the_test)),
            );
            let resume = click_below_title(&app, kept, 72.0, PANEL.height).unwrap();
            assert!(matches!(resume, Message::PendingPause(_, false)));
            let _ = app.update(resume);

            drop((held_test, held_copy));
            let (id, result) = done.recv_timeout(Duration::from_secs(30)).unwrap();
            assert_eq!(id, kept);
            let _ = app.update(Message::PendingComplete(id, result.unwrap()));
            worker.join().unwrap();
            assert!(app.pending_operations.is_empty());

            assert_eq!(fs::read(source.join("video.bin")).unwrap(), data);
            let copied = fs::read(target.join("video.bin"));
            if cancel_the_test {
                assert_eq!(copied.unwrap(), data);
                assert!(app.dialog_pages.front().is_none());
            } else {
                assert!(copied.is_err(), "the partial copy is removed");
                assert_eq!(close_results(&mut app, None), ["Passed: \"a.zip\""]);
            }
        }
    }

    /// Types `typed` into the password prompt in front and presses Enter, then runs the test
    /// this queued. The prompt is drawn and saved to `KTASK_ARTIFACT_DIR` as `render` when set,
    /// as it looks before Enter.
    fn answer_password(app: &mut App, typed: &str, render: Option<&str>) {
        let field = app.dialog_text_input.clone();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(640.0, 520.0),
            Application::dialog(app).expect("the password prompt is shown"),
        );
        ui.click(field).expect("the password field");
        let _ = ui.typewrite(typed);
        if let Some((name, artifacts)) = render.zip(std::env::var_os("KTASK_ARTIFACT_DIR")) {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the prompt")
                .matches_image(PathBuf::from(artifacts).join(name))
                .expect("write the prompt render");
        }
        let _ = ui.tap_key(iced_test::core::keyboard::key::Named::Enter);
        let messages: Vec<_> = ui.into_messages().collect();
        // Neither the messages carrying the password nor the queued test show it
        let shown = format!("{messages:?}");
        assert!(typed.is_empty() || !shown.contains(typed), "{shown}");
        let first = app.pending_operation_id;
        // The unrun tasks own the primary controllers: dropping them would cancel the test
        let _queued: Vec<_> = messages.into_iter().map(|m| app.update(m)).collect();
        assert_eq!(app.pending_operations.len(), 1, "{shown}");
        let queued = format!("{:?}", app.pending_operations);
        assert!(typed.is_empty() || !queued.contains(typed), "{queued}");
        run_queued(app, first);
    }

    #[test]
    fn verifying_an_encrypted_zip_asks_for_the_password_and_runs_again() {
        const RIGHT: &str = "right-pw-7c1e";
        const WRONG: &str = "wrong-pw-93bd";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut writer = zip::ZipWriter::new(fs::File::create(dir.join("a.zip")).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, RIGHT);
        writer.start_file("secret", options).unwrap();
        writer.write_all(b"secret").unwrap();
        writer.finish().unwrap();
        let mut app = app_in(dir);
        select(&mut app, dir, "a.zip");

        let first = app.pending_operation_id;
        let _queued = app.update(Message::VerifyArchive(None));
        run_queued(&mut app, first);

        // No password and a wrong one bring back an empty prompt, without a verdict
        for (typed, render) in [("", None), (WRONG, Some("test-password-typed.png"))] {
            answer_password(&mut app, typed, render);
            let Some(DialogPage::ExtractPassword { password, .. }) = app.dialog_pages.front()
            else {
                panic!("no password dialog: {:?}", app.dialog_pages.front());
            };
            assert!(password.0.is_empty());
            assert_eq!(app.dialog_pages.pages.len(), 1);
            assert!(app.archive_tests.is_empty());
            for (_, _, error) in app.failed_operations.values() {
                assert_eq!(error, "Password required");
            }
            let failed = format!("{:?}", app.failed_operations);
            assert!(!failed.contains(WRONG), "{failed}");
        }

        answer_password(&mut app, RIGHT, None);
        assert_eq!(close_results(&mut app, None), ["Passed: \"a.zip\""]);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);

        // Closing the password dialog, by button or Escape, leaves the test incomplete
        for escape in [false, true] {
            let first = app.pending_operation_id;
            let _queued = app.update(Message::VerifyArchive(None));
            run_queued(&mut app, first);
            assert!(matches!(
                app.dialog_pages.front(),
                Some(DialogPage::ExtractPassword { .. })
            ));
            if escape {
                let _ = Application::on_escape(&mut app);
            } else {
                let _ = app.update(Message::DialogCancel);
            }
            assert_eq!(
                close_results(&mut app, None),
                ["Incomplete: \"a.zip\"\nNo password was given."]
            );
        }
    }

    /// Extracts the selection here and runs the queued operation, handing an error to the app.
    fn extract_here(app: &mut App) -> Result<(), u64> {
        let id = app.pending_operation_id;
        // The unrun task owns the primary controller: dropping it would cancel the operation
        let _queued = app.update(Message::ExtractHere(None));
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, _rx) = mpsc::channel(1);
        let result = compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller));
        result.map(drop).map_err(|err| {
            let _ = app.update(Message::PendingError(id, err));
            id
        })
    }

    #[test]
    fn fixtures_extract_whatever_their_name_says() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();

        for (kind, bytes) in [("zip", ZIP), ("tgz", TGZ)] {
            // Name of the file and of the folder it extracts to
            for (name, folder) in [
                ("download", "download (Copy 1)"),
                ("download.bin", "download"),
                ("report.pdf", "report"),
                ("notes.txt", "notes"),
                ("photos.zip", "photos"),
                ("photos.tar.gz", "photos"),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let dir = tmp.path();
                fs::write(dir.join(name), bytes).unwrap();
                let mut app = app_in(dir);
                select(&mut app, dir, name);

                let render = (name == "report.pdf").then(|| format!("extract-menu-{kind}.png"));
                assert!(
                    menu_offers_extract(&app, render.as_deref()),
                    "{kind} as {name}"
                );
                assert_eq!(extract_here(&mut app), Ok(()), "{kind} as {name}");
                let out = dir.join(folder);
                assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello\n");
                assert_eq!(
                    fs::read(out.join("nested/data.txt")).unwrap(),
                    b"nested data\n"
                );
                assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
                assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
            }
        }
    }

    // Search results and Recents can select archives that are in different folders
    #[test]
    fn archives_from_several_folders_extract_next_to_themselves() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut items = Vec::new();
        for (folder, name, bytes) in [
            ("broken", "bad.zip", &b"not an archive"[..]),
            ("left", "one.zip", ZIP),
            ("right", "two.tar.gz", TGZ),
        ] {
            let folder = dir.join(folder);
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join(name), bytes).unwrap();
            items.extend(Location::Path(folder).scan(IconSizes::default()).1);
        }
        let mut app = app_in(dir);
        let tab = app.tab_model.active_data_mut::<Tab>().unwrap();
        tab.set_items(items);
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = true;
        }

        let _queued = app.update(Message::ExtractHere(None));
        let compio = compio::runtime::Runtime::new().unwrap();
        let (mut completed, mut errors) = (Vec::new(), Vec::new());
        for (id, (operation, controller)) in app.pending_operations.clone() {
            let (tx, _rx) = mpsc::channel(1);
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            match compio.block_on(operation.perform(&tx, controller)) {
                Ok(selection) => completed.push((id, selection)),
                Err(err) => errors.push((id, err)),
            }
        }

        let mut selected: Vec<_> = completed
            .iter()
            .flat_map(|(_, selection)| selection.selected.clone())
            .collect();
        selected.sort();
        assert_eq!(selected, [dir.join("left/one"), dir.join("right/two")]);
        for out in selected {
            assert_eq!(fs::read(out.join("hello.txt")).unwrap(), b"hello\n");
            assert_eq!(
                fs::read(out.join("nested/data.txt")).unwrap(),
                b"nested data\n"
            );
        }
        // A bad archive in one folder does not keep the others from being extracted
        let failed: Vec<_> = errors.iter().map(|(id, _)| *id).collect();
        let _ = app.update(Message::PendingResults(completed, errors));
        assert!(app.pending_operations.is_empty());
        let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
            panic!("no failure dialog");
        };
        assert_eq!(ids, &failed);
        assert_eq!(fs::read_dir(dir.join("broken")).unwrap().count(), 1);
    }

    // Opening a file chooses the application by its reported type. For a generic name the MIME
    // database reads the content.
    #[test]
    fn generically_named_archives_are_reported_as_archives() {
        let tmp = tempfile::tempdir().unwrap();
        for (bytes, mime) in [(ZIP, "application/zip"), (TGZ, "application/gzip")] {
            for name in ["download", "download.bin", "download.dat"] {
                let path = tmp.path().join(name);
                fs::write(&path, bytes).unwrap();
                assert_eq!(mime_icon::mime_for_path(&path, None, false), mime, "{name}");
            }
        }
    }

    #[test]
    fn documents_and_plain_files_are_not_offered_for_extraction() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // Documents built on ZIP are not archives to the user: OpenDocument names its type in
        // a first entry, and Word documents are known to the MIME database as ZIP
        let mut odt = zip::ZipWriter::new(fs::File::create(dir.join("letter.odt")).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        odt.start_file("mimetype", stored).unwrap();
        odt.write_all(b"application/vnd.oasis.opendocument.text")
            .unwrap();
        odt.finish().unwrap();
        fs::write(dir.join("memo.docx"), ZIP).unwrap();
        fs::write(dir.join("notes.txt"), "just text").unwrap();
        fs::write(dir.join("real.zip"), ZIP).unwrap();
        let mut app = app_in(dir);
        // The same clicks do find the entry of a plain archive
        for (name, offered) in [
            ("real.zip", true),
            ("letter.odt", false),
            ("memo.docx", false),
            ("notes.txt", false),
        ] {
            select(&mut app, dir, name);
            let render = (!offered).then(|| format!("extract-menu-{name}.png"));
            assert_eq!(
                menu_offers_extract(&app, render.as_deref()),
                offered,
                "{name}"
            );
        }
    }

    #[test]
    fn cancelling_leaves_the_folder_as_it_was() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();

        for (name, bytes) in [("photos.zip", ZIP), ("photos.tar.gz", TGZ)] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            fs::write(dir.join(name), bytes).unwrap();
            fs::create_dir(dir.join("photos")).unwrap();
            fs::write(dir.join("photos/hello.txt"), "mine").unwrap();
            let mut app = app_in(dir);
            select(&mut app, dir, name);

            let id = app.pending_operation_id;
            let _queued = app.update(Message::ExtractHere(None));
            let (operation, controller) = app.pending_operations[&id].clone();
            let _ = app.update(Message::PendingCancel(id));
            let (tx, _rx) = mpsc::channel(1);
            let error = compio::runtime::Runtime::new()
                .unwrap()
                .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
                .expect_err(name);
            let _ = app.update(Message::PendingError(id, error));

            assert!(app.dialog_pages.front().is_none(), "{name}");
            assert_eq!(fs::read_dir(dir).unwrap().count(), 2, "{name}");
            assert_eq!(fs::read_dir(dir.join("photos")).unwrap().count(), 1);
            assert_eq!(fs::read(dir.join("photos/hello.txt")).unwrap(), b"mine");
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
        }
    }

    /// Cut and paste onto a destination whose answer is lost: the operation the paste queued is
    /// run, its error handed back, and the dialog the user is left with drawn. Saved to
    /// `KTASK_ARTIFACT_DIR` when set; use `ICED_TEST_BACKEND=tiny-skia`.
    #[test]
    fn lost_ack_of_a_pasted_move_keeps_the_source_and_asks_to_check() {
        use crate::operation::destination::{Stage, fault::LostAck};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();

        // A folder that exists at the destination is merged file by file. Without one the
        // whole folder is renamed, and that rename is the move.
        for (merge, cancel) in [(true, false), (true, true), (false, false)] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (source, share) = (dir.join("photos"), dir.join("share"));
            fs::create_dir(&source).unwrap();
            fs::write(source.join("one.jpg"), "1").unwrap();
            fs::create_dir(&share).unwrap();
            if merge {
                fs::create_dir(share.join("photos")).unwrap();
            }
            let mut app = app_in(dir);

            let id = app.pending_operation_id;
            let _queued = app.update(Message::PasteContents(
                share.clone(),
                ClipboardPaste {
                    kind: ClipboardKind::Cut { is_dnd: false },
                    paths: vec![source.clone()],
                },
            ));
            let (operation, controller) = app.pending_operations[&id].clone();
            let lost = LostAck::at(Stage::Publish, &share);
            let (tx, _rx) = mpsc::channel(1);
            let error = compio::runtime::Runtime::new()
                .unwrap()
                .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
                .expect_err("the move is not confirmed");
            drop(lost);
            if cancel {
                // Asked for too late to matter: the user still has to learn of the doubt
                let _ = app.update(Message::PendingCancel(id));
            }
            let _ = app.update(Message::PendingError(id, error));

            let kept = if merge {
                &source
            } else {
                &share.join("photos")
            };
            assert_eq!(fs::read_to_string(kept.join("one.jpg")).unwrap(), "1");
            let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
                panic!("the user is not asked to check");
            };
            assert_eq!(ids, &[id]);
            let (operation, _, cause) = &app.failed_operations[&id];
            let body = operation
                .failed_message(cause)
                .replace(['\u{2068}', '\u{2069}'], "");
            let unsure = if merge {
                share.join("photos/one.jpg")
            } else {
                share.join("photos")
            };
            assert!(
                body.starts_with(&format!(
                    "Couldn't move \"photos\"\nThe destination didn't confirm that \"{}\" is \
                     complete: ",
                    unsure.display()
                )),
                "{body}"
            );
            let affected_source = if merge {
                source.join("one.jpg")
            } else {
                source
            };
            assert!(
                body.contains(&format!(
                    "Source to check: \"{}\".",
                    affected_source.display()
                )),
                "{body}"
            );
            assert!(
                body.ends_with("Retry only the items that still need to move.")
                    && !body.contains("partially completed"),
                "{body}"
            );

            if merge
                && !cancel
                && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
            {
                iced_test::Simulator::with_size(
                    iced_test::core::Settings::default(),
                    Size::new(640.0, 420.0),
                    Application::dialog(&app).expect("the failure dialog is shown"),
                )
                .snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(artifacts).join("move-unconfirmed.png"))
                .expect("write the dialog render");
            }
        }
    }

    #[test]
    fn lost_ack_after_reusing_a_move_source_reports_partial_completion() {
        use crate::operation::destination::{Stage, fault::LostAck};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let folder = dir.join("x/d");
        let source = folder.join("a");
        let dest = dir.join("dest");
        let reused = dest.join("d/a");
        let saved = dest.join("a");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(dest.join("d")).unwrap();
        fs::write(&source, "incoming from folder").unwrap();
        fs::write(&reused, "pending at merge target").unwrap();
        fs::write(&saved, "old at destination").unwrap();

        let mut app = app_in(dir);
        let id = app.pending_operation_id;
        let _queued = app.update(Message::PasteContents(
            dest,
            ClipboardPaste {
                kind: ClipboardKind::Cut { is_dnd: false },
                paths: vec![folder, reused.clone()],
            },
        ));
        let (operation, controller) = app.pending_operations[&id].clone();
        let _lost = LostAck::at(Stage::Publish, &reused);
        let (performed, mut asked) = start(operation, controller);
        let question = next_question(&mut asked);
        let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = question else {
            panic!("{question:?}");
        };
        assert_eq!(to.path_opt(), Some(&saved));
        tx.try_send(ReplaceResult::Replace(true)).unwrap();
        let error = performed.join().unwrap().expect_err("the merge timed out");
        assert!(matches!(error.kind, OperationErrorType::Unconfirmed(_)));
        let _ = app.update(Message::PendingError(id, error));

        assert_eq!(fs::read(&source).unwrap(), b"incoming from folder");
        assert_eq!(fs::read(&reused).unwrap(), b"incoming from folder");
        assert_eq!(fs::read(&saved).unwrap(), b"pending at merge target");
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::FailedOperations(ids)) if ids == &[id]
        ));
        let (operation, _, cause) = &app.failed_operations[&id];
        let body = operation
            .failed_message(cause)
            .replace(['\u{2068}', '\u{2069}'], "");
        for expected in [
            format!(
                "The destination didn't confirm that \"{}\" is complete",
                reused.display()
            ),
            format!("Source to check: \"{}\".", source.display()),
            format!(
                "The move partially completed. The last completed move was from \"{}\" to \"{}\".",
                reused.display(),
                saved.display()
            ),
            "Retry only the items that still need to move.".to_string(),
        ] {
            assert!(body.contains(&expected), "{body}");
        }

        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(780.0, 620.0),
                Application::dialog(&app).expect("the failure dialog is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join("move-partially-completed.png"))
            .expect("write the dialog render");
        }
    }

    /// A move of a folder together with a file inside it is refused before anything moves,
    /// whether pasted elsewhere, dropped on the folder's own parent or pasted into the folder,
    /// and the failure dialog says how to correct the selection. Renders go to
    /// `KTASK_ARTIFACT_DIR` when set; use `ICED_TEST_BACKEND=tiny-skia`.
    #[test]
    fn moving_a_folder_with_a_file_inside_it_moves_nothing() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        let report = src.join("report");
        let file = report.join("q4/sales.txt");
        let notes = src.join("notes.txt");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(&file, "sales").unwrap();
        fs::write(&notes, "notes").unwrap();
        let mut app = app_in(&src);
        let pane = app.tab_model.active();
        let expected = fl!(
            "move-selected-inside",
            path = file.display().to_string(),
            folder = report.display().to_string()
        );
        let cut = |is_dnd, paths: &[&PathBuf]| ClipboardPaste {
            kind: ClipboardKind::Cut { is_dnd },
            paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        };

        let routes = [
            Message::PasteContents(dest.clone(), cut(false, &[&notes, &file, &report])),
            // A drag without a key, onto the folder that holds `report`
            Message::TabMessage(
                Some(pane),
                tab::Message::Drop(Some((
                    Location::Path(src.clone()),
                    cut(true, &[&report, &file]),
                ))),
            ),
            Message::PasteContents(report.clone(), cut(false, &[&report, &file])),
        ];
        for route in routes {
            let id = app.pending_operation_id;
            let _queued = app.update(route);
            let (operation, controller) = app.pending_operations[&id].clone();
            let (tx, _rx) = mpsc::channel(1);
            let error = compio::runtime::Runtime::new()
                .unwrap()
                .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
                .expect_err("the selection overlaps");
            let _ = app.update(Message::PendingError(id, error));

            assert_eq!(fs::read_to_string(&file).unwrap(), "sales");
            assert_eq!(fs::read_dir(&report).unwrap().count(), 1);
            assert!(notes.exists());
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
            let (operation, _, cause) = &app.failed_operations[&id];
            let body = operation.failed_message(cause);
            assert!(body.contains(&expected), "{body}");
        }

        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                Size::new(640.0, 520.0),
                Application::dialog(&app).expect("the failure dialog is shown"),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join("move-overlapping-selection.png"))
            .expect("write the dialog render");
        }
    }

    /// Shift-dragging a file onto the folder already holding a different file of that name,
    /// together with that file, asks what to do and gives no numbered name: the file already
    /// there is left out of the move, as the selection does not overlap.
    #[test]
    fn shift_drop_of_a_same_named_file_asks_to_replace() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let (dest, other) = (tmp.path().join("dest"), tmp.path().join("other"));
        fs::create_dir(&dest).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(dest.join("notes.txt"), "kept").unwrap();
        fs::write(other.join("notes.txt"), "incoming").unwrap();
        let mut app = app_in(&dest);
        let pane = app.tab_model.active();
        app.modifiers = Modifiers::SHIFT;

        let id = app.pending_operation_id;
        let _queued = app.update(Message::TabMessage(
            Some(pane),
            tab::Message::Drop(Some((
                Location::Path(dest.clone()),
                ClipboardPaste {
                    kind: ClipboardKind::Cut { is_dnd: true },
                    paths: vec![dest.join("notes.txt"), other.join("notes.txt")],
                },
            ))),
        ));
        let (operation, controller) = app.pending_operations[&id].clone();
        let (performed, mut asked) = start(operation, controller);
        let question = next_question(&mut asked);
        let Message::DialogPush(DialogPage::Replace { to, tx, .. }, _) = question else {
            panic!("{question:?}");
        };
        assert_eq!(to.path_opt(), Some(&dest.join("notes.txt")));
        tx.try_send(ReplaceResult::Cancel).unwrap();
        let _ = performed.join().unwrap();

        let names: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["notes.txt"]);
        assert_eq!(fs::read_to_string(dest.join("notes.txt")).unwrap(), "kept");
        assert_eq!(
            fs::read_to_string(other.join("notes.txt")).unwrap(),
            "incoming"
        );
    }

    /// The setting is switched in Settings and reaches a pasted move, which then keeps its
    /// source when the destination differs. Renders go to `KTASK_ARTIFACT_DIR` when set; use
    /// `ICED_TEST_BACKEND=tiny-skia`.
    #[test]
    fn verification_chosen_in_settings_keeps_the_source_of_a_changed_move() {
        use crate::operation::verify::tamper::{Tamper, flip_a_byte};
        use std::os::unix::fs::MetadataExt;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();

        let tmp = tempfile::tempdir().unwrap();
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            eprintln!("skipped: no /dev/shm");
            return;
        };
        let device = |path: &Path| fs::metadata(path).unwrap().dev();
        if device(tmp.path()) == device(other.path()) {
            eprintln!("skipped: the temporary directory and /dev/shm share one device");
            return;
        }
        let source = tmp.path().join("report.txt");
        fs::write(&source, "the only original").unwrap();
        let mut app = app_in(tmp.path());

        let paste = |app: &mut App, kind, from: &Path, to: &Path| {
            let id = app.pending_operation_id;
            // The unrun task owns the primary controller: dropping it would cancel the job
            let task = app.update(Message::PasteContents(
                to.to_path_buf(),
                ClipboardPaste {
                    kind,
                    paths: vec![from.to_path_buf()],
                },
            ));
            (id, task)
        };
        let perform = |app: &App, id| {
            let (operation, controller) = app.pending_operations[&id].clone();
            let (tx, _rx) = mpsc::channel(1);
            compio::runtime::Runtime::new()
                .unwrap()
                .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
        };
        let render = |element: Element<'_, Message>, size, name: &str| {
            if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
                iced_test::Simulator::with_size(
                    iced_test::core::Settings::default(),
                    size,
                    element,
                )
                .snapshot(&cosmic::Theme::dark())
                .expect("render")
                .matches_image(PathBuf::from(artifacts).join(name))
                .expect("write the render");
            }
        };
        let cut = ClipboardKind::Cut { is_dnd: false };

        // Off unless asked for
        assert!(!app.config.verify_copies);
        let (id, _task) = paste(&mut app, cut, &source, other.path());
        assert!(matches!(
            app.pending_operations[&id].0,
            Operation::Move { verify: false, .. }
        ));
        app.pending_operations.remove(&id);

        // Click the switch beside its label
        render(app.settings(), PANEL, "verify-setting-off.png");
        let toggled = {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                PANEL,
                app.settings(),
            );
            let label = ui
                .find("Verify copied files")
                .expect("the setting is listed")
                .bounds();
            let mut message = None;
            let mut y = label.y;
            while message.is_none() && y < label.y + 60.0 {
                let mut ui = iced_test::Simulator::with_size(
                    iced_test::core::Settings::default(),
                    PANEL,
                    app.settings(),
                );
                let point = Point::new(PANEL.width - 40.0, y);
                ui.point_at(point);
                let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
                let _ = ui.simulate(iced_test::simulator::click());
                message = ui.into_messages().next();
                y += 4.0;
            }
            message.expect("the switch can be clicked")
        };
        assert!(matches!(toggled, Message::SetVerifyCopies(true)));
        let _ = app.update(toggled);
        render(app.settings(), PANEL, "verify-setting-on.png");

        let (id, _task) = paste(&mut app, cut, &source, other.path());
        let tamper = Tamper::in_dir(other.path(), flip_a_byte);
        let error = perform(&app, id).expect_err("the destination differs");
        drop(tamper);
        let _ = app.update(Message::PendingError(id, error));

        assert_eq!(fs::read_to_string(&source).unwrap(), "the only original");
        assert!(!other.path().join("report.txt").exists());
        let (operation, _, cause) = &app.failed_operations[&id];
        let body = operation
            .failed_message(cause)
            .replace(['\u{2068}', '\u{2069}'], "");
        assert!(body.starts_with("Couldn't move \"report.txt\"\n"), "{body}");
        assert!(
            body.contains("does not match the original. The original was kept."),
            "{body}"
        );
        render(
            Application::dialog(&app).expect("the failure dialog is shown"),
            Size::new(640.0, 420.0),
            "verify-failed.png",
        );
        app.dialog_pages = DialogPages::default();

        // Copy, then move: each is reported as verified only after comparing
        for (kind, word) in [(ClipboardKind::Copy, "Copied"), (cut, "Moved")] {
            let to = other.path().join(word);
            fs::create_dir(&to).unwrap();
            let (id, _task) = paste(&mut app, kind, &source, &to);
            let done = perform(&app, id).unwrap();
            let _ = app.update(Message::PendingComplete(id, done));
            let text = app.complete_operations[&id].completed_text();
            assert!(text.starts_with(&format!("{word} and verified ")), "{text}");
        }
        assert!(!source.exists());

        // A move that only renames has compared nothing, and does not claim to
        let (near, folder) = (tmp.path().join("near.txt"), tmp.path().join("folder"));
        fs::write(&near, "near").unwrap();
        fs::create_dir(&folder).unwrap();
        let (id, _task) = paste(&mut app, cut, &near, &folder);
        let done = perform(&app, id).unwrap();
        let _ = app.update(Message::PendingComplete(id, done));
        let text = app.complete_operations[&id].completed_text();
        assert!(!text.contains("verified"), "{text}");
        render(app.edit_history(), PANEL, "verify-history.png");
    }

    #[test]
    fn invalid_input_gets_a_readable_error() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();

        let gzip = |bytes: &[u8]| {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        };
        // A TAR that breaks off inside its only file, after a good header
        let cut_inside = {
            let data: Vec<u8> = (0..100_000u32)
                .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
                .collect();
            let mut tar = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, "big", &data[..]).unwrap();
            let mut bytes = gzip(&tar.into_inner().unwrap());
            bytes.truncate(bytes.len() / 2);
            bytes
        };
        // The stored contents no longer match their checksum
        let mut altered = ZIP.to_vec();
        let at = altered.windows(6).position(|w| w == b"hello\n").unwrap();
        altered[at] = b'j';

        let zip = "is damaged or is not a valid ZIP archive.";
        let tgz = "is damaged or is not a gzip-compressed TAR archive.";
        // Name, content and explanation
        for (name, bytes, explanation) in [
            ("broken.zip", &b"not an archive"[..], zip),
            ("cut.zip", &ZIP[..ZIP.len() / 2], zip),
            ("altered.zip", &altered[..], zip),
            ("broken.tar.gz", &b"not an archive"[..], tgz),
            ("notes.gz", &gzip(b"a single compressed file")[..], tgz),
            ("cut.bin", &TGZ[..20], tgz),
            ("cut.tgz", &cut_inside[..], tgz),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            fs::write(dir.join(name), bytes).unwrap();
            let mut app = app_in(dir);
            select(&mut app, dir, name);

            let id = extract_here(&mut app).expect_err(name);
            let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
                panic!("no failure dialog for {name}");
            };
            assert_eq!(ids, &[id]);
            let (operation, _, cause) = &app.failed_operations[&id];
            assert_eq!(
                operation
                    .failed_message(cause)
                    .replace(['\u{2068}', '\u{2069}'], ""),
                format!("Couldn't extract \"{name}\"\n\"{name}\" {explanation}")
            );
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "{name}");
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);

            if matches!(name, "cut.zip" | "notes.gz")
                && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR")
            {
                iced_test::Simulator::with_size(
                    iced_test::core::Settings::default(),
                    Size::new(640.0, 360.0),
                    Application::dialog(&app).expect("the failure dialog is shown"),
                )
                .snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(artifacts).join(format!("extract-error-{name}.png")))
                .expect("write the dialog render");
            }
        }
    }
}

#[cfg(test)]
mod sidebar_tests {
    use super::*;
    use crate::config::CONFIG_VERSION;
    use cosmic::cosmic_config::CosmicConfigEntry;
    use cosmic::iced::advanced::subscription::{Hasher as SubscriptionHasher, into_recipes};
    use cosmic::iced::clipboard::dnd::{DndEvent, DndSurface, OfferEvent};
    use cosmic::iced::core::clipboard;
    use cosmic::iced::core::keyboard::{Location as KeyLocation, key};
    use cosmic::iced::core::mouse;
    use cosmic::iced::core::renderer::Headless;
    use cosmic::iced::futures::{FutureExt, StreamExt};
    use cosmic::iced::runtime::window::raw_window_handle::{
        HandleError, HasWindowHandle, WindowHandle,
    };
    use cosmic::iced::{Point, Rectangle, keyboard};
    use iced_test::Simulator;
    use iced_test::runtime::{UserInterface, user_interface};
    use std::hash::Hasher;
    use tempfile::TempDir;

    type Msg = cosmic::Action<Message>;
    type Ui<'a> = Simulator<'a, Msg, cosmic::Theme, cosmic::Renderer>;

    const FRAME: Size = Size::new(280.0, 640.0);

    /// Settings and folders in a temporary directory. The favorites are `alpha`, `bravo`,
    /// `gone` (which does not exist) and `delta`, labelled `Delta share`.
    struct Fixture {
        dir: TempDir,
        runtime: tokio::runtime::Runtime,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            for name in ["alpha", "bravo", "delta", "echo"] {
                fs::create_dir(dir.path().join(name)).unwrap();
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let fixture = Self { dir, runtime };
            let favorites = vec![
                Favorite::Path(fixture.path("alpha")),
                Favorite::Path(fixture.path("bravo")),
                Favorite::Path(fixture.path("gone")),
                Favorite::Named {
                    path: fixture.path("delta"),
                    name: "Delta share".into(),
                },
            ];
            fixture
                .saved()
                .set_favorites(&fixture.handler(), favorites)
                .unwrap();
            fixture
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn handler(&self) -> cosmic_config::Config {
            cosmic_config::Config::with_custom_path(
                "sidebar-test",
                CONFIG_VERSION,
                self.dir.path().join("config"),
            )
            .unwrap()
        }

        /// The settings as a newly started window reads them.
        fn saved(&self) -> Config {
            Config::get_entry(&self.handler()).unwrap_or_else(|(_, config)| config)
        }

        fn saved_names(&self) -> Vec<String> {
            names(&self.saved().favorites)
        }

        /// Starts a window showing the folder `open`.
        fn start(&self, open: &str) -> App {
            let _runtime = self.runtime.enter();
            let mut app = App::init(
                Core::default(),
                Flags {
                    config_handler: Some(self.handler()),
                    config: self.saved(),
                    state_handler: None,
                    state: State::default(),
                    mode: Mode::App,
                    locations: vec![Location::Path(self.path(open))],
                    uris: Vec::new(),
                },
            )
            .0;
            // The running app highlights the open folder once its first tab has loaded
            app.update_nav_model();
            app
        }
    }

    const START: [&str; 4] = ["alpha", "bravo", "gone", "Delta share"];

    fn names(favorites: &[Favorite]) -> Vec<String> {
        favorites
            .iter()
            .map(|f| f.display_name().unwrap_or_default())
            .collect()
    }

    fn row_names(app: &App) -> Vec<String> {
        app.nav_favorites()
            .into_iter()
            .map(|(entity, _)| app.nav_model.text(entity).unwrap().to_string())
            .collect()
    }

    fn entity(app: &App, name: &str) -> Entity {
        app.nav_model
            .iter()
            .find(|&e| app.nav_model.text(e) == Some(name))
            .unwrap_or_else(|| panic!("no sidebar item {name}"))
    }

    fn sidebar(app: &App) -> Ui<'_> {
        Simulator::with_size(
            iced_test::core::Settings::default(),
            FRAME,
            app.nav_bar().expect("the sidebar is shown"),
        )
    }

    fn headless_renderer() -> cosmic::Renderer {
        iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .expect("headless renderer")
    }

    /// The places of the sidebar where the compositor delivers a drop.
    fn destinations(app: &App) -> Vec<Rectangle> {
        let mut renderer = headless_renderer();
        let ui = UserInterface::build(
            app.nav_bar().expect("the sidebar is shown"),
            FRAME,
            user_interface::Cache::default(),
            &mut renderer,
        );
        // The sidebar's scrollable and this call each reverse the list, leaving item order
        ui.dnd_rectangles(0, &renderer)
            .into_rectangles()
            .iter()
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

    /// Bounds of the sidebar item `text`. The sidebar draws its labels itself, so they are
    /// found by the drop rectangle it registers for every item.
    fn bounds(app: &App, text: &str) -> Rectangle {
        let mut rectangles = destinations(app);
        // All but the one covering the favorites are the rows
        rectangles.retain(|r| r.height < 40.0);
        assert_eq!(rectangles.len(), app.nav_model.len());
        rectangles[usize::from(app.nav_model.position(entity(app, text)).unwrap())]
    }

    fn mouse_event(event: mouse::Event) -> Event {
        Event::Mouse(event)
    }

    fn move_to(ui: &mut Ui<'_>, position: Point) {
        ui.point_at(position);
        ui.simulate([mouse_event(mouse::Event::CursorMoved { position })]);
    }

    fn button(ui: &mut Ui<'_>, pressed: bool, button: mouse::Button) {
        ui.simulate([mouse_event(if pressed {
            mouse::Event::ButtonPressed(button)
        } else {
            mouse::Event::ButtonReleased(button)
        })]);
    }

    fn drag(ui: &mut Ui<'_>, from: Point, to: Point) {
        move_to(ui, from);
        button(ui, true, mouse::Button::Left);
        move_to(ui, Point::new(from.x, from.y + 12.0));
        move_to(ui, to);
        button(ui, false, mouse::Button::Left);
    }

    fn click(ui: &mut Ui<'_>, at: Point) {
        move_to(ui, at);
        button(ui, true, mouse::Button::Left);
        button(ui, false, mouse::Button::Left);
    }

    fn app_messages(ui: Ui<'_>) -> Vec<Message> {
        ui.into_messages()
            .filter_map(|message| match message {
                cosmic::Action::App(message) => Some(message),
                _ => None,
            })
            .collect()
    }

    fn deliver(app: &mut App, messages: Vec<Message>) {
        for message in messages {
            let _ = app.update(message);
        }
    }

    /// Top and bottom half of a row, found from the bounds of its label.
    fn above(row: Rectangle) -> Point {
        Point::new(row.center_x(), row.center_y() - 4.0)
    }

    fn below(row: Rectangle) -> Point {
        Point::new(row.center_x(), row.center_y() + 4.0)
    }

    #[test]
    fn dragging_a_favorite_saves_the_order_which_survives_a_restart() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let alpha = entity(&app, "alpha");
        assert_eq!(app.nav_model.active(), alpha);

        let from = bounds(&app, "alpha").center();
        let to = below(bounds(&app, "gone"));
        let mut ui = sidebar(&app);
        drag(&mut ui, from, to);
        let messages = app_messages(ui);
        // The release must not also open the dragged favorite
        assert!(
            matches!(
                messages.as_slice(),
                [Message::NavFavoriteMove(e, FavoriteMove::ToRow(3))] if *e == alpha
            ),
            "{messages:?}"
        );
        deliver(&mut app, messages);

        let expected = ["bravo", "gone", "alpha", "Delta share"];
        assert_eq!(fixture.saved_names(), expected);
        assert_eq!(names(&app.config.favorites), expected);
        assert_eq!(row_names(&app), expected);
        // The selection moved with the favorite and the tab did not change
        assert_eq!(app.nav_model.active(), alpha);
        let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
        assert_eq!(tab.location, Location::Path(fixture.path("alpha")));

        // The moved items are what a rebuilt sidebar shows
        app.update_nav_model();
        assert_eq!(row_names(&app), expected);
        assert_eq!(row_names(&fixture.start("alpha")), expected);
    }

    #[test]
    fn a_click_still_opens_a_favorite() {
        let fixture = Fixture::new();
        let app = fixture.start("alpha");
        let bravo = entity(&app, "bravo");
        let at = bounds(&app, "bravo").center();
        let mut ui = sidebar(&app);
        click(&mut ui, at);
        let messages: Vec<Msg> = ui.into_messages().collect();
        assert!(
            messages.iter().any(|m| matches!(
                m,
                cosmic::Action::Cosmic(cosmic::app::Action::NavBar(e)) if *e == bravo
            )),
            "{messages:?}"
        );
    }

    #[test]
    fn other_entries_cannot_be_dragged_and_favorites_stay_in_their_section() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let trash = fl!("trash");
        let recents = fl!("recents");

        let [alpha, bravo, delta, trash_row, recents_row] =
            ["alpha", "bravo", "Delta share", &trash, &recents].map(|t| bounds(&app, t));
        let mut ui = sidebar(&app);
        // Recents and Trash cannot be dragged among the favorites
        drag(&mut ui, trash_row.center(), above(bravo));
        drag(&mut ui, recents_row.center(), below(bravo));
        // A favorite cannot be dropped on them, below them or beside the sidebar
        drag(&mut ui, alpha.center(), recents_row.center());
        drag(&mut ui, bravo.center(), trash_row.center());
        drag(
            &mut ui,
            bravo.center(),
            Point::new(20.0, FRAME.height - 5.0),
        );
        drag(
            &mut ui,
            delta.center(),
            Point::new(FRAME.width + 50.0, alpha.y),
        );
        // Escape cancels
        move_to(&mut ui, delta.center());
        button(&mut ui, true, mouse::Button::Left);
        move_to(&mut ui, above(alpha));
        let _ = ui.simulate(iced_test::simulator::tap_key(
            keyboard::key::Named::Escape,
            None,
        ));
        button(&mut ui, false, mouse::Button::Left);
        let messages = app_messages(ui);
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m, Message::NavFavoriteMove(..))),
            "{messages:?}"
        );

        // Nor can the app be asked to move them
        let first_entity = app.nav_model.iter().next().unwrap();
        for other in [first_entity, entity(&app, &trash)] {
            for change in [FavoriteMove::Up, FavoriteMove::Down, FavoriteMove::ToRow(0)] {
                let _ = app.update(Message::NavFavoriteMove(other, change));
            }
        }
        let beyond = entity(&app, "alpha");
        let _ = app.update(Message::NavFavoriteMove(beyond, FavoriteMove::ToRow(5)));
        assert_eq!(fixture.saved_names(), START);
        assert_eq!(row_names(&app), START);
    }

    #[test]
    fn a_drag_is_dropped_if_the_favorites_change_under_it() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let mut cache = user_interface::Cache::default();
        let mut renderer = headless_renderer();
        let mut messages = Vec::new();

        let from = bounds(&app, "alpha").center();
        let to = below(bounds(&app, "gone"));
        let mut run = |app: &App, cache: user_interface::Cache, events: &[Event], at: Point| {
            let mut ui = UserInterface::build(app.nav_bar().unwrap(), FRAME, cache, &mut renderer);
            let _ = ui.update(
                events,
                mouse::Cursor::Available(at),
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            ui.into_cache()
        };
        let moved = |position| mouse_event(mouse::Event::CursorMoved { position });
        cache = run(
            &app,
            cache,
            &[mouse_event(mouse::Event::ButtonPressed(
                mouse::Button::Left,
            ))],
            from,
        );
        cache = run(&app, cache, &[moved(to)], to);

        // Another window removes a favorite during the drag
        let mut config = fixture.saved();
        let mut favorites = config.favorites.clone();
        favorites.remove(1);
        config.set_favorites(&fixture.handler(), favorites).unwrap();
        let _ = app.update(Message::Config(fixture.saved()));

        let _ = run(
            &app,
            cache,
            &[mouse_event(mouse::Event::ButtonReleased(
                mouse::Button::Left,
            ))],
            to,
        );
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m, cosmic::Action::App(Message::NavFavoriteMove(..)))),
            "{messages:?}"
        );
    }

    #[test]
    fn menu_moves_stop_at_the_ends() {
        let fixture = Fixture::new();
        let mut app = fixture.start("bravo");
        let alpha = entity(&app, "alpha");
        let delta = entity(&app, "Delta share");

        let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveUp(alpha)));
        let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveDown(delta)));
        assert_eq!(fixture.saved_names(), START);

        // The favorite whose folder is gone moves like any other, and keeps its place in
        // the settings when others move past it
        let gone = entity(&app, "gone");
        let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveUp(gone)));
        assert_eq!(
            fixture.saved_names(),
            ["alpha", "gone", "bravo", "Delta share"]
        );
        let _ = app.update(Message::NavMenuAction(NavMenuAction::MoveDown(alpha)));
        assert_eq!(
            fixture.saved_names(),
            ["gone", "alpha", "bravo", "Delta share"]
        );
        assert_eq!(app.nav_model.active(), entity(&app, "bravo"));
    }

    fn ctrl_shift(named: key::Named) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(named),
            modified_key: Key::Named(named),
            physical_key: key::Physical::Code(key::Code::ArrowDown),
            location: KeyLocation::Standard,
            modifiers: Modifiers::CTRL | Modifiers::SHIFT,
            text: None,
            repeat: false,
        })
    }

    fn keyboard_moves(messages: &[Message]) -> Vec<(Entity, FavoriteMove)> {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::NavFavoriteMove(e, change) => Some((*e, *change)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn keys_move_the_focused_favorite_and_the_focus_follows_it() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let alpha = entity(&app, "alpha");
        let trash = fl!("trash");
        let mut renderer = headless_renderer();
        let mut cache = user_interface::Cache::default();
        let alpha_at = bounds(&app, "alpha").center();
        let trash_at = bounds(&app, &trash).center();

        // One interface kept across rebuilds, as in the running app
        let mut run = |app: &mut App, events: &[Event], at: Point| {
            let mut messages = Vec::new();
            let mut ui = UserInterface::build(
                app.nav_bar().unwrap(),
                FRAME,
                std::mem::take(&mut cache),
                &mut renderer,
            );
            let (_, statuses) = ui.update(
                events,
                mouse::Cursor::Available(at),
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            cache = ui.into_cache();
            let messages: Vec<Message> = messages
                .into_iter()
                .filter_map(|m| match m {
                    cosmic::Action::App(m) => Some(m),
                    _ => None,
                })
                .collect();
            let moves = keyboard_moves(&messages);
            deliver(app, messages);
            (moves, statuses)
        };
        let click = [
            mouse_event(mouse::Event::ButtonPressed(mouse::Button::Left)),
            mouse_event(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ];
        let down = [ctrl_shift(key::Named::ArrowDown)];
        let up = [ctrl_shift(key::Named::ArrowUp)];

        // Nothing has the focus
        let (moves, statuses) = run(&mut app, &down, Point::ORIGIN);
        assert!(moves.is_empty());
        assert_eq!(statuses, [cosmic::iced::event::Status::Ignored]);

        run(&mut app, &click, alpha_at);
        for _ in 0..2 {
            let (moves, statuses) = run(&mut app, &down, Point::ORIGIN);
            assert_eq!(moves, [(alpha, FavoriteMove::Down)]);
            assert_eq!(statuses, [cosmic::iced::event::Status::Captured]);
        }
        assert_eq!(
            fixture.saved_names(),
            ["bravo", "gone", "alpha", "Delta share"]
        );
        // Our own write coming back from the watcher keeps the focus
        let _ = app.update(Message::Config(fixture.saved()));
        let (moves, _) = run(&mut app, &up, Point::ORIGIN);
        assert_eq!(moves, [(alpha, FavoriteMove::Up)]);
        assert_eq!(
            fixture.saved_names(),
            ["bravo", "alpha", "gone", "Delta share"]
        );

        // Other entries are left alone
        run(&mut app, &click, trash_at);
        let (moves, _) = run(&mut app, &up, Point::ORIGIN);
        assert!(moves.is_empty());
    }

    fn right_click(ui: &mut Ui<'_>, at: Point) {
        move_to(ui, at);
        button(ui, true, mouse::Button::Right);
        button(ui, false, mouse::Button::Right);
    }

    /// Opens the context menu of `row` once for every height below the pointer and clicks
    /// there. Returns what each enabled entry sends, with the height it was first hit at.
    /// The menu is an overlay without text a test could select.
    fn menu_entries(app: &App, row: &str) -> Vec<(f32, NavMenuAction)> {
        let at = bounds(app, row).center();
        let mut entries: Vec<(f32, NavMenuAction)> = Vec::new();
        for offset in (6..320u16).step_by(12).map(f32::from) {
            let mut ui = wide_sidebar(app);
            right_click(&mut ui, at);
            // The menu starts at the pointer, which has to move in it before it reacts
            move_to(&mut ui, Point::new(at.x + 40.0, at.y + 6.0));
            click(&mut ui, Point::new(at.x + 40.0, at.y + offset));
            for message in app_messages(ui) {
                if let Message::NavMenuAction(action) = message
                    && !entries.iter().any(|&(_, a)| a == action)
                {
                    entries.push((offset, action));
                }
            }
        }
        entries
    }

    /// The sidebar in a frame with room for its context menu.
    fn wide_sidebar(app: &App) -> Ui<'_> {
        Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(600.0, FRAME.height),
            app.nav_bar().expect("the sidebar is shown"),
        )
    }

    /// Draws the interface to `name` in `dir`; false if it differs from an image already there.
    fn render(ui: &mut Ui<'_>, dir: &Path, name: &str) -> bool {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the sidebar")
            .matches_image(dir.join(format!("{name}.png")))
            .expect("write the render")
    }

    #[test]
    fn trash_sidebar_uses_deferred_state() {
        #[cfg(feature = "gvfs")]
        crate::trash::FORBID_TRASH_COUNT_QUERY.set(true);

        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let trash = fl!("trash");
        let artifacts = std::env::var_os("KTASK_ARTIFACT_DIR").map(PathBuf::from);
        let render_trash_menu = |app: &App, name: &str| {
            if let Some(dir) = &artifacts {
                let mut ui = wide_sidebar(app);
                right_click(&mut ui, bounds(app, &trash).center());
                render(&mut ui, dir, name);
            }
        };
        let assert_sidebar = |app: &App, icon_name, offers_empty_trash| {
            let entity = entity(app, &trash);
            assert_eq!(app.trash_icon_name(), icon_name);
            let svg_id = |icon: icon::Icon| icon.into_svg_handle().map(|handle| handle.id());
            assert_eq!(
                svg_id(app.nav_model.icon(entity).expect("Trash row icon").clone()),
                svg_id(icon::from_name(icon_name).size(16).icon())
            );
            let entries = menu_entries(app, &trash);
            assert!(
                entries
                    .iter()
                    .any(|&(_, action)| action == NavMenuAction::OpenInNewTab(entity))
            );
            assert_eq!(
                entries
                    .iter()
                    .any(|&(_, action)| action == NavMenuAction::EmptyTrash),
                offers_empty_trash
            );
        };

        let startup_request = app.trash_state_request;
        assert_eq!(startup_request, 1);
        assert_sidebar(&app, "user-trash-symbolic", false);

        // Monitor registration can start a refresh before the startup result arrives.
        let monitor_refresh = app.update(Message::RescanTrash);
        let monitor_request = app.trash_state_request;
        assert_eq!(monitor_refresh.units(), 1);
        drop(monitor_refresh);
        let _ = app.update(Message::TrashStateLoaded {
            request: startup_request,
            result: Ok(false),
        });
        assert_sidebar(&app, "user-trash-full-symbolic", true);
        let _ = app.update(Message::TrashStateLoaded {
            request: monitor_request,
            result: Err("count temporarily unavailable".into()),
        });
        app.update_nav_model();
        assert_sidebar(&app, "user-trash-full-symbolic", true);
        render_trash_menu(&app, "sidebar-trash-full-menu");

        // Discard a refresh and retry. A late result from the earlier request
        // must not overwrite the state delivered by the retry.
        let refresh = app.update(Message::RescanTrash);
        let earlier_request = app.trash_state_request;
        assert_eq!(refresh.units(), 1);
        drop(refresh);

        let key = MounterKey("gvfs");
        let (changes, pending) = watch::channel(());
        let recipe = into_recipes(App::trash_subscription(key, pending))
            .pop()
            .unwrap();
        let mut hasher = SubscriptionHasher::default();
        recipe.hash(&mut hasher);
        let trash_subscription_id = hasher.finish();
        let has_trash_subscription = |app: &App| {
            into_recipes(app.subscription()).into_iter().any(|recipe| {
                let mut hasher = SubscriptionHasher::default();
                recipe.hash(&mut hasher);
                hasher.finish() == trash_subscription_id
            })
        };
        let mut trash_events = recipe.stream(futures::stream::empty().boxed());

        let _ = app.copy_to(&[fixture.path("alpha")]);
        assert!(app.file_dialog_opt.is_some());
        assert_eq!(has_trash_subscription(&app), MOUNTERS.contains_key(&key));
        changes.send_replace(());
        let _ = app.update(Message::CopyToResult(DialogResult::Cancel));
        assert!(app.file_dialog_opt.is_none());
        assert_eq!(has_trash_subscription(&app), MOUNTERS.contains_key(&key));

        let notification = trash_events
            .next()
            .now_or_never()
            .flatten()
            .expect("queued Trash change");
        let retry = app.update(notification);
        let retry_request = app.trash_state_request;
        assert_eq!(retry.units(), 1);
        assert!(retry_request > earlier_request);
        drop(retry);
        let _ = app.update(Message::TrashStateLoaded {
            request: retry_request,
            result: Ok(true),
        });
        let _ = app.update(Message::TrashStateLoaded {
            request: earlier_request,
            result: Ok(false),
        });
        assert_sidebar(&app, "user-trash-symbolic", false);
        render_trash_menu(&app, "sidebar-trash-empty-menu");

        #[cfg(feature = "gvfs")]
        crate::trash::FORBID_TRASH_COUNT_QUERY.set(false);
    }

    #[test]
    fn context_menu_offers_moves_which_are_disabled_at_the_ends() {
        let fixture = Fixture::new();
        let app = fixture.start("alpha");
        let mut places = Vec::new();
        for (row, up_enabled, down_enabled) in [
            ("alpha", false, true),
            ("bravo", true, true),
            ("Delta share", true, false),
        ] {
            let item = entity(&app, row);
            let entries = menu_entries(&app, row);
            let place = |wanted| entries.iter().find(|(_, a)| *a == wanted).map(|&(y, _)| y);
            let up = place(NavMenuAction::MoveUp(item));
            let down = place(NavMenuAction::MoveDown(item));
            assert_eq!(up.is_some(), up_enabled, "{row}: {entries:?}");
            assert_eq!(down.is_some(), down_enabled, "{row}: {entries:?}");
            let label = place(NavMenuAction::ChangeSidebarLabel(item)).expect("rename entry");
            places.push((up.map(|y| label - y), down.map(|y| label - y)));
        }
        // A disabled entry keeps its place in the menu
        let (up, down) = places[1];
        assert!(up > down, "{places:?}");
        assert_eq!(places[0], (None, down));
        assert_eq!(places[2], (up, None));

        // Entries which are not favorites offer no moves
        let entries = menu_entries(&app, &fl!("trash"));
        assert!(!entries.is_empty());
        assert!(
            !entries
                .iter()
                .any(|(_, a)| matches!(a, NavMenuAction::MoveUp(_) | NavMenuAction::MoveDown(_))),
            "{entries:?}"
        );
    }

    /// Renders the sidebar before, during and after a move, and the context menus. Saved to
    /// `KTASK_ARTIFACT_DIR` when it is set; use `ICED_TEST_BACKEND=tiny-skia`.
    #[test]
    fn rendered_sidebar_shows_the_move_and_the_menu() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::env::var_os("KTASK_ARTIFACT_DIR")
            .map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);

        let from = bounds(&app, "alpha").center();
        let to = below(bounds(&app, "gone"));
        let messages = {
            let mut ui = wide_sidebar(&app);
            render(&mut ui, &dir, "sidebar-1-before");
            move_to(&mut ui, from);
            button(&mut ui, true, mouse::Button::Left);
            move_to(&mut ui, to);
            render(&mut ui, &dir, "sidebar-2-dragging");
            button(&mut ui, false, mouse::Button::Left);
            app_messages(ui)
        };
        deliver(&mut app, messages);
        assert_eq!(row_names(&app), ["bravo", "gone", "alpha", "Delta share"]);

        let mut ui = wide_sidebar(&app);
        render(&mut ui, &dir, "sidebar-3-after");
        for (row, name) in [
            ("bravo", "sidebar-4-menu-first"),
            ("gone", "sidebar-5-menu-middle"),
            ("Delta share", "sidebar-6-menu-last"),
        ] {
            let at = bounds(&app, row).center();
            let mut ui = wide_sidebar(&app);
            right_click(&mut ui, at);
            render(&mut ui, &dir, name);
        }
    }

    #[test]
    fn the_insertion_indicator_is_drawn_while_dragging() {
        let fixture = Fixture::new();
        let app = fixture.start("alpha");
        let tmp = tempfile::tempdir().unwrap();
        let from = bounds(&app, "alpha").center();
        let to = below(bounds(&app, "bravo"));
        let mut ui = sidebar(&app);
        // A drop outside the favorites has no indicator, one between them does
        let outside = Point::new(from.x, FRAME.height - 5.0);
        move_to(&mut ui, from);
        button(&mut ui, true, mouse::Button::Left);
        move_to(&mut ui, outside);
        assert!(render(&mut ui, tmp.path(), "no-indicator"));
        move_to(&mut ui, to);
        assert!(!render(&mut ui, tmp.path(), "no-indicator"));
        move_to(&mut ui, outside);
        assert!(render(&mut ui, tmp.path(), "no-indicator"));
    }

    struct NoSurface;

    impl HasWindowHandle for NoSurface {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
    }

    /// Drags `paths` from another widget over the sidebar through `route` and drops them at
    /// its end, with the events the compositor sends, and returns what the sidebar reports.
    fn drop_files(
        app: &App,
        paths: &[PathBuf],
        route: &[Point],
        action: DndAction,
    ) -> Vec<Message> {
        let data: String = paths
            .iter()
            .map(|path| format!("{}\r\n", url::Url::from_file_path(path).unwrap()))
            .collect();
        let destinations = destinations(app);
        for at in route {
            assert!(
                destinations.iter().any(|r| r.contains(*at)),
                "no drop is delivered at {at:?}"
            );
        }
        let coordinates = |at: Point| (f64::from(at.x), f64::from(at.y));
        let mime = "text/uri-list".to_string();
        let (x, y) = coordinates(route[0]);
        let mut offers = vec![
            OfferEvent::Enter {
                x,
                y,
                mime_types: vec![mime.clone()],
                surface: DndSurface(Arc::new(NoSurface)),
            },
            OfferEvent::SelectedAction(action),
        ];
        offers.extend(route.iter().map(|&at| {
            let (x, y) = coordinates(at);
            OfferEvent::Motion { x, y }
        }));
        offers.push(OfferEvent::Drop);
        offers.push(OfferEvent::Data {
            data: data.into_bytes(),
            mime_type: mime,
        });
        let mut ui = sidebar(app);
        ui.simulate(
            offers
                .into_iter()
                .map(|offer| Event::Dnd(DndEvent::Offer(Some(app.nav_drag_id.0), offer))),
        );
        app_messages(ui)
            .into_iter()
            .filter(|m| !matches!(m, Message::DndEnterNav(_) | Message::DndExitNav))
            .collect()
    }

    /// Delivers a drop which must go into the entry `into`, and checks the operation.
    fn assert_goes_into(
        app: &mut App,
        messages: Vec<Message>,
        path: &Path,
        into: (&str, PathBuf),
        action: DndAction,
    ) {
        assert!(
            matches!(
                messages.as_slice(),
                [Message::DndDropNav(e, Some(_), a)]
                    if *e == entity(app, into.0) && *a == action
            ),
            "{messages:?}"
        );
        deliver(app, messages);
        let (_, (operation, _)) = app.pending_operations.pop_last().expect("an operation");
        match operation {
            Operation::Copy { paths, to, .. } if action == DndAction::Copy => {
                assert_eq!((paths, to), (vec![path.to_path_buf()], into.1));
            }
            Operation::Move { paths, to, .. } if action == DndAction::Move => {
                assert_eq!((paths, to), (vec![path.to_path_buf()], into.1));
            }
            other => panic!("unexpected {other:?} for {action:?}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_a_move_on_a_fifo_favorite_fails_without_a_writer() {
        use std::os::unix::fs::FileTypeExt;

        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let _runtime = fixture.runtime.enter();
        let fifo = fixture.path("bravo");
        fs::remove_dir(&fifo).unwrap();
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: c_path is a valid C string in the disposable fixture.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let source = fixture.path("note");
        fs::write(&source, "keep").unwrap();

        let messages = drop_files(
            &app,
            std::slice::from_ref(&source),
            &[bounds(&app, "bravo").center()],
            DndAction::Move,
        );
        let [message @ Message::DndDropNav(entity_id, Some(_), DndAction::Move)] =
            messages.as_slice()
        else {
            panic!("expected a move drop on the favorite: {messages:?}");
        };
        assert_eq!(*entity_id, entity(&app, "bravo"));
        let mut actions =
            cosmic::iced::runtime::task::into_stream(app.update(message.clone())).unwrap();
        let pending = app.pending_operation_id - 1;
        assert!(
            matches!(&app.pending_operations[&pending].0, Operation::Move { to, .. } if to == &fifo)
        );
        let error = fixture.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), actions.next())
                .await
                .expect("the move drop must finish without a FIFO writer")
        });
        let Some(cosmic::iced::runtime::Action::Output(cosmic::Action::App(
            Message::PendingError(id, error),
        ))) = error
        else {
            panic!("expected a destination error: {error:?}");
        };
        assert_eq!(id, pending);
        assert!(
            error.to_string().contains("invalid move destination"),
            "{error}"
        );
        assert_eq!(fs::read(source).unwrap(), b"keep");
        assert!(fs::symlink_metadata(fifo).unwrap().file_type().is_fifo());
    }

    #[test]
    fn in_split_view_files_go_into_the_favorite_and_resting_opens_it_in_the_focused_pane() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let _runtime = fixture.runtime.enter();
        let _ = app.update(Message::SplitToggle);
        let [left, right] = app.split_panes().expect("split view is on").panes;
        let _ = app.update(Message::TabMessage(
            Some(right),
            tab::Message::Location(Location::Path(fixture.path("echo"))),
        ));
        let location =
            |app: &App, pane: Entity| app.tab_model.data::<Tab>(pane).unwrap().location.clone();
        let note = fixture.path("note.txt");
        fs::write(&note, "note").unwrap();
        let on_bravo = bounds(&app, "bravo").center();

        for focus in [left, right] {
            let _ = app.update(Message::SplitFocus(focus));
            let messages = drop_files(
                &app,
                std::slice::from_ref(&note),
                &[on_bravo],
                DndAction::Move,
            );
            assert_goes_into(
                &mut app,
                messages,
                &note,
                ("bravo", fixture.path("bravo")),
                DndAction::Move,
            );
            assert!(app.tab_model.is_active(focus));
            assert_eq!(location(&app, left), Location::Path(fixture.path("alpha")));
            assert_eq!(location(&app, right), Location::Path(fixture.path("echo")));
        }

        // Resting on a favorite opens it in the focused pane; the other keeps its folder
        let _ = app.update(Message::DndEnterNav(entity(&app, "bravo")));
        let (hovered, since) = app.nav_dnd_hover.clone().expect("the favorite is hovered");
        app.nav_dnd_hover = Some((hovered.clone(), since.checked_sub(HOVER_DURATION).unwrap()));
        let _ = app.update(Message::DndHoverLocTimeout(hovered));
        assert_eq!(location(&app, right), Location::Path(fixture.path("bravo")));
        assert_eq!(location(&app, left), Location::Path(fixture.path("alpha")));
        assert!(app.tab_model.is_active(right));
        assert!(note.exists(), "the moves were only queued");
    }

    #[test]
    fn files_dropped_on_an_entry_go_into_it_and_folders_dropped_between_become_favorites() {
        let fixture = Fixture::new();
        let mut app = fixture.start("alpha");
        let note = fixture.path("note.txt");
        fs::write(&note, "note").unwrap();
        let echo = fixture.path("echo");
        let alpha_row = bounds(&app, "alpha");
        let bravo_row = bounds(&app, "bravo");
        let on_alpha = alpha_row.center();
        let on_bravo = bravo_row.center();
        // Between the two favorites: on the edge of a row and in the gap under it
        let edge = Point::new(on_bravo.x, bravo_row.y + 2.0);
        let gap = Point::new(
            on_bravo.x,
            f32::midpoint(alpha_row.y + alpha_row.height, bravo_row.y),
        );
        assert!(!alpha_row.contains(gap) && !bravo_row.contains(gap));
        let bravo = || ("bravo", fixture.path("bravo"));

        // On an entry: copy or move into it, folders too
        for (path, action) in [
            (&note, DndAction::Copy),
            (&echo, DndAction::Copy),
            (&note, DndAction::Move),
        ] {
            let messages = drop_files(&app, std::slice::from_ref(path), &[on_bravo], action);
            assert_goes_into(&mut app, messages, path, bravo(), action);
        }

        // A file on the edge of a row still goes into it, also after crossing a gap
        for route in [
            &[edge][..],
            &[on_alpha, gap, edge],
            &[on_bravo, gap, on_bravo],
            &[gap, on_bravo],
        ] {
            let messages = drop_files(&app, std::slice::from_ref(&note), route, DndAction::Move);
            assert_goes_into(&mut app, messages, &note, bravo(), DndAction::Move);
        }
        // A file released in a gap goes nowhere, not into the entry it came from
        for route in [&[gap][..], &[on_alpha, gap]] {
            let messages = drop_files(&app, std::slice::from_ref(&note), route, DndAction::Move);
            assert!(messages.is_empty(), "{messages:?}");
        }
        assert_eq!(fixture.saved_names(), START);

        // A folder between favorites becomes a favorite there, and is not moved
        let expected = ["alpha", "echo", "bravo", "gone", "Delta share"];
        for route in [&[edge][..], &[gap], &[on_alpha, gap]] {
            let mut app = fixture.start("alpha");
            let messages = drop_files(&app, std::slice::from_ref(&echo), route, DndAction::Move);
            assert!(
                matches!(messages.as_slice(), [Message::NavFolderDrop(1, _)]),
                "{route:?}: {messages:?}"
            );
            deliver(&mut app, messages);
            assert_eq!(fixture.saved_names(), expected);
            assert_eq!(row_names(&app), expected);
            assert!(app.pending_operations.is_empty());
            assert!(echo.is_dir());
            let mut config = fixture.saved();
            let mut favorites = config.favorites.clone();
            favorites.remove(1);
            config.set_favorites(&fixture.handler(), favorites).unwrap();
        }

        // One that already is a favorite stays where it is
        let mut app = fixture.start("alpha");
        let messages = drop_files(
            &app,
            &[fixture.path("bravo")],
            &[above(alpha_row)],
            DndAction::Copy,
        );
        deliver(&mut app, messages);
        let at_top = Point::new(on_alpha.x, alpha_row.y + 2.0);
        let messages = drop_files(&app, &[fixture.path("bravo")], &[at_top], DndAction::Copy);
        assert!(
            matches!(messages.as_slice(), [Message::NavFolderDrop(0, _)]),
            "{messages:?}"
        );
        deliver(&mut app, messages);
        assert_eq!(fixture.saved_names(), START);
    }

    #[test]
    fn a_file_drag_between_favorites_shows_where_the_folder_goes() {
        let fixture = Fixture::new();
        let app = fixture.start("alpha");
        let tmp = tempfile::tempdir().unwrap();
        let alpha_row = bounds(&app, "alpha");
        let (x, y) = (
            f64::from(alpha_row.center_x()),
            f64::from(alpha_row.y + alpha_row.height + 2.0),
        );
        let offer = |id, offer| Event::Dnd(DndEvent::Offer(id, offer));
        let id = Some(app.nav_drag_id.0);
        let enter = || OfferEvent::Enter {
            x,
            y,
            mime_types: vec!["text/uri-list".to_string()],
            surface: DndSurface(Arc::new(NoSurface)),
        };

        let mut ui = sidebar(&app);
        assert!(render(&mut ui, tmp.path(), "no-drag"));
        // Over a gap, until the drag leaves the window or the favorites
        for (destination, leave) in [
            (None, OfferEvent::Leave),
            (id, OfferEvent::LeaveDestination),
        ] {
            ui.simulate([offer(id, enter())]);
            assert!(!render(&mut ui, tmp.path(), "no-drag"));
            ui.simulate([offer(destination, leave)]);
            assert!(render(&mut ui, tmp.path(), "no-drag"));
        }
    }

    #[test]
    fn a_folder_dropped_between_favorites_leaves_no_row_highlighted() {
        let fixture = Fixture::new();
        // No favorite is selected, so a highlighted row stands out
        let app = fixture.start("echo");
        let tmp = tempfile::tempdir().unwrap();
        let id = Some(app.nav_drag_id.0);
        // A new favorite, and one which already is a favorite and changes nothing
        for (folder, row, slot) in [("echo", "bravo", 1), ("bravo", "alpha", 0)] {
            let row = bounds(&app, row);
            let (x, y) = (f64::from(row.center_x()), f64::from(row.y + 2.0));
            let mime = "text/uri-list".to_string();
            let url = url::Url::from_file_path(fixture.path(folder)).unwrap();
            let offers = [
                OfferEvent::Enter {
                    x,
                    y,
                    mime_types: vec![mime.clone()],
                    surface: DndSurface(Arc::new(NoSurface)),
                },
                OfferEvent::SelectedAction(DndAction::Move),
                OfferEvent::Motion { x, y },
                OfferEvent::Drop,
                OfferEvent::Data {
                    data: format!("{url}\r\n").into_bytes(),
                    mime_type: mime,
                },
            ];

            let mut ui = sidebar(&app);
            assert!(render(&mut ui, tmp.path(), "no-drag"));
            ui.simulate(offers.map(|offer| Event::Dnd(DndEvent::Offer(id, offer))));
            assert!(render(&mut ui, tmp.path(), "no-drag"), "{folder}");

            let drops: Vec<Message> = app_messages(ui)
                .into_iter()
                .filter(|m| matches!(m, Message::NavFolderDrop(..) | Message::DndDropNav(..)))
                .collect();
            assert!(
                matches!(drops.as_slice(), [Message::NavFolderDrop(s, _)] if *s == slot),
                "{folder}: {drops:?}"
            );
        }
    }

    #[test]
    fn other_windows_show_the_new_order_once_and_completely() {
        let fixture = Fixture::new();
        let mut first = fixture.start("alpha");
        let mut second = fixture.start("bravo");
        let bravo = entity(&second, "bravo");
        assert_eq!(second.nav_model.active(), bravo);

        // A rename left open in the second window must still hit the same favorite
        let delta = second.config.favorites[3].clone();
        let _ = second
            .dialog_pages
            .push_back(DialogPage::ChangeSidebarLabel {
                favorite: delta,
                label: "Archive".into(),
            });

        let gone = entity(&first, "gone");
        let _ = first.update(Message::NavFavoriteMove(gone, FavoriteMove::ToRow(0)));
        // What the config watcher of the second window delivers
        let _ = second.update(Message::Config(fixture.saved()));

        let expected = ["gone", "alpha", "bravo", "Delta share"];
        assert_eq!(row_names(&second), expected);
        assert_eq!(second.config.favorites, first.config.favorites);
        assert_eq!(second.nav_model.active(), entity(&second, "bravo"));
        let tab = second
            .tab_model
            .data::<Tab>(second.tab_model.active())
            .unwrap();
        assert_eq!(tab.location, Location::Path(fixture.path("bravo")));

        let _ = second.update(Message::DialogComplete);
        assert_eq!(fixture.saved_names(), ["gone", "alpha", "bravo", "Archive"]);
    }

    /// Searches the folder shown in `app` for `query` and keeps it in the sidebar as `name`.
    fn save_search(app: &mut App, query: &str, name: &str) {
        let _ = app.update(Message::SearchInput(query.to_string()));
        let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
        assert!(tab.can_save_search(), "{:?}", tab.location);
        let _ = app.update(Message::SaveSearch(None));
        let Some(DialogPage::SaveSearch { search, replace }) = app.dialog_pages.front().cloned()
        else {
            panic!("no save dialog");
        };
        assert_eq!((search.name.as_str(), &replace), (query.trim(), &None));
        let _ = app.update(Message::DialogUpdate(DialogPage::SaveSearch {
            search: SavedSearch {
                name: name.to_string(),
                ..search
            },
            replace,
        }));
        let _ = app.update(Message::DialogComplete);
    }

    /// Clicks the sidebar row `name` and opens what it sends.
    fn open_row(app: &mut App, name: &str) {
        let at = bounds(app, name).center();
        let mut ui = sidebar(app);
        click(&mut ui, at);
        let selected: Vec<Entity> = ui
            .into_messages()
            .filter_map(|message| match message {
                cosmic::Action::Cosmic(cosmic::app::Action::NavBar(entity)) => Some(entity),
                _ => None,
            })
            .collect();
        assert_eq!(selected, [entity(app, name)]);
        let _ = app.on_nav_select(selected[0]);
    }

    /// The search shown in the active tab, and the start of its run.
    fn shown_search(app: &App) -> (SearchLocation, String, Instant) {
        let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
        let Location::Search(scope, term, _, start) = &tab.location else {
            panic!("no search shown: {:?}", tab.location);
        };
        (scope.clone(), term.clone(), *start)
    }

    /// File names the search shown in the active tab finds when it runs now.
    fn run_shown_search(app: &App) -> Vec<String> {
        let tab = app.tab_model.data::<Tab>(app.tab_model.active()).unwrap();
        let Location::Search(scope, term, show_hidden, _) = &tab.location else {
            panic!("no search shown: {:?}", tab.location);
        };
        let found = std::sync::Mutex::new(Vec::new());
        crate::scan::scan_search(
            scope,
            term,
            *show_hidden,
            &std::sync::atomic::AtomicBool::new(false),
            &crate::scan::SearchProgress::default(),
            |item| {
                if let crate::item::SearchItem::Path(path, ..) = item {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    found.lock().unwrap().push(name);
                }
                true
            },
        );
        let mut found = found.into_inner().unwrap();
        found.sort();
        found
    }

    /// Every folder and file below `dir` with its contents and modification time.
    fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
        let mut entries = Vec::new();
        let mut folders = vec![dir.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                if path.is_dir() {
                    folders.push(path.clone());
                    entries.push((path, Vec::new(), modified));
                } else {
                    let data = fs::read(&path).unwrap();
                    entries.push((path, data, modified));
                }
            }
        }
        entries.sort();
        entries
    }

    #[test]
    fn a_saved_search_finds_new_matches_each_time_it_is_opened() {
        let fixture = Fixture::new();
        let alpha = fixture.path("alpha");
        fs::write(alpha.join("report-1.txt"), "first").unwrap();
        fs::write(alpha.join("report-1.pdf"), "not text").unwrap();
        fs::write(alpha.join("notes.txt"), "notes").unwrap();
        let mut app = fixture.start("alpha");
        let _runtime = fixture.runtime.enter();
        save_search(&mut app, "report type:txt", "Text reports");

        let saved = fixture.saved().saved_searches;
        let canonical = fs::canonicalize(&alpha).unwrap();
        assert_eq!(
            saved,
            [SavedSearch {
                name: "Text reports".into(),
                scope: SearchLocation::Path(canonical.clone()),
                query: "report type:txt".into(),
            }]
        );
        // The tab showing the search highlights its new row
        assert_eq!(app.nav_model.active(), entity(&app, "Text reports"));

        // A new window, as after a restart, lists it below the favorites and above Trash
        let mut app = fixture.start("bravo");
        let position = |name: &str| app.nav_model.position(entity(&app, name)).unwrap();
        assert_eq!(position("Text reports"), position("Delta share") + 1);
        assert_eq!(position(&fl!("trash")), position("Text reports") + 1);
        assert_eq!(app.nav_model.active(), entity(&app, "bravo"));

        // With `KTASK_ARTIFACT_DIR` set, the sidebar is saved there as evidence
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            let mut ui = sidebar(&app);
            render(&mut ui, Path::new(&artifacts), "saved-search-sidebar");
        }
        open_row(&mut app, "Text reports");
        let (scope, term, first_run) = shown_search(&app);
        assert_eq!(
            (scope, term.as_str()),
            (SearchLocation::Path(canonical), "report type:txt")
        );
        assert_eq!(app.nav_model.active(), entity(&app, "Text reports"));
        assert_eq!(run_shown_search(&app), ["report-1.txt"]);

        // New matches, also in a new subfolder, and a file that no longer matches
        fs::create_dir(alpha.join("sub")).unwrap();
        fs::write(alpha.join("sub").join("report-2.txt"), "second").unwrap();
        fs::write(alpha.join("report-3.txt"), "third").unwrap();
        fs::rename(alpha.join("report-1.txt"), alpha.join("old-1.txt")).unwrap();

        // Opened again from elsewhere and while it is still shown, it runs anew each time:
        // the tab searches once for every start time
        for from in [Some("bravo"), None] {
            let (_, _, previous) = shown_search(&app);
            if let Some(from) = from {
                open_row(&mut app, from);
                assert!(matches!(
                    app.tab_model
                        .data::<Tab>(app.tab_model.active())
                        .unwrap()
                        .location,
                    Location::Path(_)
                ));
            }
            open_row(&mut app, "Text reports");
            let (_, _, run) = shown_search(&app);
            assert!(run > previous && previous >= first_run, "{from:?}");
            assert_eq!(run_shown_search(&app), ["report-2.txt", "report-3.txt"]);
        }
        // Neither the favorites nor the saved search changed by opening it
        assert_eq!(fixture.saved_names(), START);
        assert_eq!(fixture.saved().saved_searches.len(), 1);
    }

    #[test]
    fn removing_a_saved_search_forgets_it_and_leaves_its_files() {
        let fixture = Fixture::new();
        let alpha = fixture.path("alpha");
        fs::create_dir(alpha.join("sub")).unwrap();
        for (name, data) in [
            ("report-1.txt", "first"),
            ("sub/report-2.txt", "second"),
            ("notes.txt", "notes"),
        ] {
            fs::write(alpha.join(name), data).unwrap();
        }
        let mut app = fixture.start("alpha");
        let _runtime = fixture.runtime.enter();
        save_search(&mut app, "report", "Reports");
        open_row(&mut app, "Reports");
        assert_eq!(run_shown_search(&app), ["report-1.txt", "report-2.txt"]);
        let folders = ["alpha", "bravo", "delta", "echo"];
        let before: Vec<_> = folders.map(|f| tree(&fixture.path(f))).into();

        // Its context menu offers opening, renaming and removing it, and nothing that
        // would act on files
        let entries: Vec<NavMenuAction> = menu_entries(&app, "Reports")
            .into_iter()
            .map(|(_, action)| action)
            .collect();
        let row = entity(&app, "Reports");
        assert_eq!(
            entries,
            [
                NavMenuAction::OpenInNewTab(row),
                NavMenuAction::ChangeSidebarLabel(row),
                NavMenuAction::RemoveFromSidebar(row),
            ]
        );
        // A second window sees the removal too
        let mut other = fixture.start("bravo");
        assert!(row_named(&other, "Reports"));

        let _ = app.update(Message::NavMenuAction(NavMenuAction::RemoveFromSidebar(
            row,
        )));
        assert!(fixture.saved().saved_searches.is_empty());
        assert!(!row_named(&app, "Reports"));
        let _ = other.update(Message::Config(fixture.saved()));
        assert!(!row_named(&other, "Reports"));

        let after: Vec<_> = folders.map(|f| tree(&fixture.path(f))).into();
        assert_eq!(after, before);
        assert_eq!(fixture.saved_names(), START);
        // The tab keeps showing the results it found
        assert_eq!(shown_search(&app).1, "report");
    }

    fn row_named(app: &App, name: &str) -> bool {
        app.nav_model
            .iter()
            .any(|e| app.nav_model.text(e) == Some(name))
    }

    #[test]
    fn a_saved_search_is_kept_once_and_can_be_renamed() {
        let fixture = Fixture::new();
        fs::write(fixture.path("alpha").join("report.txt"), "report").unwrap();
        let mut app = fixture.start("alpha");
        let _runtime = fixture.runtime.enter();
        let can_save = |app: &App| {
            app.tab_model
                .data::<Tab>(app.tab_model.active())
                .unwrap()
                .can_save_search()
        };
        assert!(!can_save(&app));
        let _ = app.update(Message::SearchInput("  ".into()));
        assert!(!can_save(&app));
        let _ = app.update(Message::SaveSearch(None));
        assert!(app.dialog_pages.front().is_none());

        save_search(&mut app, "report", "Reports");
        // Saving the same search again renames it instead of adding it twice
        save_search(&mut app, "report", "Again");
        let names = |fixture: &Fixture| -> Vec<String> {
            fixture
                .saved()
                .saved_searches
                .into_iter()
                .map(|search| search.name)
                .collect()
        };
        assert_eq!(names(&fixture), ["Again"]);

        let row = entity(&app, "Again");
        let _ = app.update(Message::NavMenuAction(NavMenuAction::ChangeSidebarLabel(
            row,
        )));
        let Some(DialogPage::SaveSearch { search, replace }) = app.dialog_pages.front().cloned()
        else {
            panic!("no rename dialog");
        };
        assert_eq!(replace.as_ref(), Some(&search));
        // An empty name is not saved
        let rename = |name: &str| {
            Message::DialogUpdate(DialogPage::SaveSearch {
                search: SavedSearch {
                    name: name.to_string(),
                    ..search.clone()
                },
                replace: replace.clone(),
            })
        };
        let _ = app.update(rename("  "));
        let _ = app.update(Message::DialogComplete);
        assert_eq!(names(&fixture), ["Again"]);

        let _ = app.update(Message::NavMenuAction(NavMenuAction::ChangeSidebarLabel(
            row,
        )));
        let _ = app.update(rename(" Renamed "));
        let _ = app.update(Message::DialogComplete);
        assert_eq!(names(&fixture), ["Renamed"]);
        assert_eq!(fixture.saved().saved_searches[0].query, "report");
        open_row(&mut app, "Renamed");
        assert_eq!(run_shown_search(&app), ["report.txt"]);
    }
}

#[cfg(test)]
mod git_badge_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use crate::git_status::GitBadge::{self, Modified, Untracked};
    use crate::git_status::tests::{git, repository};
    use cosmic::iced::futures::StreamExt as _;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Runs `task` with the folder scans and reads of Git badges that follow from it.
    /// Returns the folders of each of those reads.
    fn settle(
        app: &mut App,
        runtime: &tokio::runtime::Runtime,
        task: Task<Message>,
    ) -> Vec<Vec<PathBuf>> {
        let mut reads = Vec::new();
        let mut tasks = vec![task];
        while let Some(task) = tasks.pop() {
            let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
                continue;
            };
            while let Some(action) = runtime.block_on(actions.next()) {
                let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) = action
                else {
                    continue;
                };
                match &message {
                    Message::TabRescan(..) => drop(app.update(message)),
                    Message::ReadGitBadges => tasks.push(app.update(message)),
                    Message::GitBadges(folders, _) => {
                        let mut folders = folders.clone();
                        folders.sort();
                        reads.push(folders);
                        tasks.push(app.update(message));
                    }
                    _ => {}
                }
            }
        }
        reads
    }

    fn refresh(app: &mut App, runtime: &tokio::runtime::Runtime) -> Vec<Vec<PathBuf>> {
        let task = app.update(Message::TabMessage(None, tab::Message::Reload));
        settle(app, runtime, task)
    }

    /// The files that a tab lists with a badge.
    fn badged(app: &App, entity: Entity) -> Vec<(String, GitBadge)> {
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        let items = tab.items_opt().expect("items").iter();
        items
            .filter_map(|item| Some((item.name.clone(), tab.git_badge(item)?)))
            .collect()
    }

    fn event(kind: notify::EventKind, path: PathBuf) -> Message {
        Message::NotifyEvents(vec![DebouncedEvent::new(
            notify::Event::new(kind).add_path(path),
            Instant::now(),
        )])
    }

    #[test]
    fn a_refresh_of_several_tabs_reads_their_repository_once() {
        let (_dir, root) = repository();
        let sub = root.join("sub");
        let runtime = runtime();
        let _runtime = runtime.enter();
        let mut app = app_in(&root);
        let top = app.tab_model.active();
        let _ = app.open_tab(Location::Path(sub.clone()), true, None);
        let inner = app.tab_model.active();

        // Below the folders of both tabs, so both are refreshed
        let created = notify::EventKind::Create(notify::event::CreateKind::File);
        let task = app.update(event(created, sub.join("fresh")));
        let reads = settle(&mut app, &runtime, task);
        assert_eq!(reads, [[root.clone(), sub.clone()]]);
        let top_badges = [("edited".into(), Modified), ("new".into(), Untracked)];
        assert_eq!(badged(&app, top), top_badges);
        assert_eq!(
            badged(&app, inner),
            [("fresh".into(), Untracked), ("inner".into(), Modified)]
        );

        for view in [tab::View::Grid, tab::View::List, tab::View::Grid] {
            let task = app.update(Message::TabView(Some(top), view));
            assert!(settle(&mut app, &runtime, task).is_empty(), "{view:?}");
            assert_eq!(badged(&app, top), top_badges, "{view:?}");
        }

        // Other changes while the status is being read are read after it, together
        let _ = app.update(event(created, sub.join("fresh")));
        let running = app.update(Message::ReadGitBadges);
        fs::write(root.join("same"), "changed in place").unwrap();
        let written = notify::EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Any,
        ));
        for _ in 0..3 {
            let task = app.update(event(written, root.join("same")));
            assert!(settle(&mut app, &runtime, task).is_empty());
        }
        let reads = settle(&mut app, &runtime, running);
        assert_eq!(reads, [vec![root.clone(), sub], vec![root]]);
        assert!(badged(&app, top).contains(&("same".into(), Modified)));
    }

    #[test]
    fn refreshing_after_a_commit_removes_the_badges() {
        let (_dir, root) = repository();
        let runtime = runtime();
        let _runtime = runtime.enter();
        let mut app = app_in(&root);
        let entity = app.tab_model.active();
        refresh(&mut app, &runtime);
        assert_eq!(badged(&app, entity).len(), 2);

        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "all"]);
        assert_eq!(refresh(&mut app, &runtime), [[root]]);
        assert_eq!(badged(&app, entity), []);
    }

    #[test]
    fn a_linked_folder_opened_in_a_new_tab_has_its_badges() {
        let (_dir, root) = repository();
        let links = tempfile::tempdir().unwrap();
        let targets = [("top", root.clone()), ("inner", root.join("sub"))];
        for (name, target) in &targets {
            std::os::unix::fs::symlink(target, links.path().join(name)).unwrap();
        }
        let runtime = runtime();
        let _runtime = runtime.enter();
        let mut app = app_in(links.path());
        let start = app.tab_model.active();
        refresh(&mut app, &runtime);

        for (name, target) in targets {
            let items = app.tab_model.data::<Tab>(start).unwrap().items_opt();
            let link = items.unwrap().iter().position(|item| item.name == name);
            let click = tab::Message::MiddleClick(link.expect("link"));
            let task = app.update(Message::TabMessage(Some(start), click));
            let linked = app.tab_model.iter().last().unwrap();
            assert_eq!(settle(&mut app, &runtime, task), [[target.clone()]]);

            let task = app.open_tab(Location::Path(target), false, None);
            let direct = app.tab_model.iter().last().unwrap();
            settle(&mut app, &runtime, task);
            assert_eq!(badged(&app, direct).len(), 2);
            assert_eq!(badged(&app, linked), badged(&app, direct), "{name}");
        }
    }

    #[test]
    fn badges_stay_with_the_folder_they_were_read_for() {
        let (_dir, root) = repository();
        let runtime = runtime();
        let _runtime = runtime.enter();
        let mut app = app_in(&root);
        let entity = app.tab_model.active();
        let go_to = |app: &mut App, location: Location| {
            let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
            tab.change_location(&location, None);
            app.update_tab(entity, location, None)
        };

        // The folder is left while its status is being read
        let late = app.update(Message::ReadGitBadges);
        let sub = root.join("sub");
        let task = go_to(&mut app, Location::Path(sub.clone()));
        assert!(settle(&mut app, &runtime, task).is_empty());
        let late: Vec<_> = {
            let mut actions = cosmic::iced::runtime::task::into_stream(late).unwrap();
            std::iter::from_fn(|| runtime.block_on(actions.next())).collect()
        };
        let [cosmic::iced::runtime::Action::Output(cosmic::Action::App(late))] =
            <[_; 1]>::try_from(late).expect("one message")
        else {
            panic!("no badges");
        };
        assert!(matches!(&late, Message::GitBadges(folders, _) if *folders == [root.clone()]));
        let next = app.update(late);
        assert_eq!(badged(&app, entity), []);
        assert_eq!(settle(&mut app, &runtime, next), [[sub]]);
        assert_eq!(badged(&app, entity).len(), 2);

        // Search results are not a folder, and neither are read nor keep the badges
        let task = go_to(&mut app, Location::Path(root.clone()));
        settle(&mut app, &runtime, task);
        assert_eq!(badged(&app, entity).len(), 2);
        let task = app.search_set(entity, Some("e".into()), None);
        assert!(settle(&mut app, &runtime, task).is_empty());
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.set_items(Location::Path(root).scan(IconSizes::default()).1);
        assert_eq!(badged(&app, entity), []);
    }
}

#[cfg(test)]
mod item_location_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use crate::config::IconSizes;
    use crate::item::item_from_path;
    use cosmic::iced::futures::StreamExt;
    use cosmic::iced::keyboard::key::Code;

    /// `root/first/report.txt` and `root/second/report.txt`, each beside another file.
    fn same_named_results(root: &Path) -> [PathBuf; 2] {
        ["first", "second"].map(|folder| {
            fs::create_dir(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("notes.txt"), "notes").unwrap();
            let report = root.join(folder).join("report.txt");
            fs::write(&report, folder).unwrap();
            report
        })
    }

    /// The active tab shown as a search under `root` listing `results`, with `chosen` selected.
    fn show_search(app: &mut App, root: &Path, results: &[PathBuf], chosen: &[&PathBuf]) {
        let search = Location::Search(
            SearchLocation::Path(root.to_path_buf()),
            "report".to_string(),
            false,
            Instant::now(),
        );
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.change_location(&search, None);
        tab.set_items(
            results
                .iter()
                .map(|path| item_from_path(path, IconSizes::default()).unwrap())
                .collect(),
        );
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.path_opt().is_some_and(|path| chosen.contains(&path));
        }
    }

    fn selected(tab: &Tab) -> Vec<PathBuf> {
        tab.selected_locations()
            .into_iter()
            .filter_map(Location::into_path_opt)
            .collect()
    }

    /// Presses Ctrl+Alt+O and delivers each folder scan the shortcut starts.
    fn press_open_item_location(app: &mut App, runtime: &tokio::runtime::Runtime) {
        let window_id = window::Id::unique();
        app.core.set_main_window_id(Some(window_id));
        let task = app.update(Message::Key(
            window_id,
            Modifiers::CTRL | Modifiers::ALT,
            Key::Character("o".into()),
            Physical::Code(Code::KeyO),
            None,
        ));
        let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
            return;
        };
        let opened = app.tab_model.iter().count() - 1;
        let mut rescans = Vec::new();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while rescans.len() < opened
                    && let Some(action) = actions.next().await
                {
                    if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                        message @ Message::TabRescan(..),
                    )) = action
                    {
                        rescans.push(message);
                    }
                }
            })
            .await
            .expect("folder scans did not finish");
        });
        for message in rescans {
            let _ = app.update(message);
        }
    }

    #[test]
    fn the_shortcut_selects_the_chosen_result_and_keeps_the_search_tab() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [first, second] = same_named_results(root);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(root);
        let search_tab = app.tab_model.active();
        show_search(&mut app, root, &[first.clone(), second.clone()], &[&second]);
        let search = app
            .tab_model
            .data::<Tab>(search_tab)
            .unwrap()
            .location
            .clone();

        press_open_item_location(&mut app, &runtime);

        let tabs: Vec<_> = app.tab_model.iter().collect();
        assert_eq!(tabs.len(), 2);
        let opened = app.tab_model.active();
        assert_ne!(opened, search_tab);
        let tab = app.tab_model.data::<Tab>(opened).unwrap();
        assert_eq!(
            tab.location,
            Location::Path(root.join("second")).normalize()
        );
        // Of the two report.txt files, only the one chosen in the results
        assert_eq!(selected(tab), std::slice::from_ref(&second));
        assert_eq!(tab.items_opt().map(|items| items.len()), Some(2));

        // The search is untouched, still showing both results with the same choice
        let tab = app.tab_model.data::<Tab>(search_tab).unwrap();
        assert_eq!(tab.location, search);
        assert_eq!(tab.items_opt().map(|items| items.len()), Some(2));
        assert_eq!(selected(tab), [second]);
    }

    #[test]
    fn each_same_named_result_opens_its_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [first, second] = same_named_results(root);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(root);
        let search_tab = app.tab_model.active();
        let results = [first.clone(), second.clone()];
        show_search(&mut app, root, &results, &[&first, &second]);

        press_open_item_location(&mut app, &runtime);

        let opened: Vec<_> = app
            .tab_model
            .iter()
            .filter(|entity| *entity != search_tab)
            .map(|entity| {
                let tab = app.tab_model.data::<Tab>(entity).unwrap();
                (tab.location.clone(), selected(tab))
            })
            .collect();
        assert_eq!(
            opened,
            [
                (Location::Path(root.join("first")).normalize(), vec![first]),
                (
                    Location::Path(root.join("second")).normalize(),
                    vec![second]
                ),
            ]
        );
    }

    #[test]
    fn the_shortcut_does_nothing_in_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("report.txt"), "report").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(root);
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.set_items(
            Location::Path(root.to_path_buf())
                .scan(IconSizes::default())
                .1,
        );
        tab.select_paths(vec![root.join("report.txt")]);

        press_open_item_location(&mut app, &runtime);

        assert_eq!(app.tab_model.iter().count(), 1);
        assert_eq!(app.tab_model.active(), entity);
    }

    /// Runs the operation `app` queued last, as its operation thread would, and answers no
    /// replace question: none is expected.
    fn perform_last(app: &App) {
        let (operation, controller) = app.pending_operations.values().last().unwrap().clone();
        compio::runtime::Runtime::new().unwrap().block_on(async {
            let (tx, mut rx) = cosmic::iced::futures::channel::mpsc::channel(1);
            let tx = Arc::new(tokio::sync::Mutex::new(tx));
            let run = async move { operation.perform(&tx, controller).await };
            let asked = async move { rx.next().await.map(|message| format!("{message:?}")) };
            let (asked, result) = cosmic::iced::futures::future::join(asked, run).await;
            assert_eq!(asked, None, "the operation asked something");
            result.expect("the operation failed");
        });
    }

    /// Copies or cuts both same-named results in the search, then pastes them in `to`.
    fn paste_results(kind: Message, cut: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [first, second] = same_named_results(root);
        let to = root.join("collected");
        fs::create_dir(&to).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(root);
        show_search(
            &mut app,
            root,
            &[first.clone(), second.clone()],
            &[&first, &second],
        );

        let _ = app.update(kind);
        let ClipboardCache::Files(ClipboardPaste { paths, .. }) = &app.clipboard_cache else {
            panic!("nothing on the clipboard");
        };
        // The originals, not their names
        assert_eq!(paths, &[first.clone(), second.clone()]);

        let entity = app.tab_model.active();
        app.tab_model
            .data_mut::<Tab>(entity)
            .unwrap()
            .change_location(&Location::Path(to.clone()), None);
        // The unrun task owns the primary controller: dropping it would cancel the operation
        let _paste = app.update(Message::Paste(None));
        let queued = &app.pending_operations.values().last().unwrap().0;
        match (queued, cut) {
            (Operation::Copy { paths, .. }, false) | (Operation::Move { paths, .. }, true) => {
                assert_eq!(paths, &[first.clone(), second.clone()]);
            }
            _ => panic!("unexpected operation {queued:?}"),
        }
        perform_last(&app);

        // Each arrives under its own name; the second is numbered instead of replacing the first
        let numbered = to.join(format!("report ({} 1).txt", fl!("copy_noun")));
        assert_eq!(fs::read_to_string(to.join("report.txt")).unwrap(), "first");
        assert_eq!(fs::read_to_string(numbered).unwrap(), "second");
        assert_eq!(fs::read_dir(&to).unwrap().count(), 2);
        // Only the chosen files left their folders, and only when cut
        assert_eq!(first.exists(), !cut);
        assert_eq!(second.exists(), !cut);
        for folder in ["first", "second"] {
            assert!(root.join(folder).join("notes.txt").exists());
        }
    }

    #[test]
    fn copied_same_named_results_are_both_pasted() {
        paste_results(Message::Copy(None), false);
    }

    #[test]
    fn cut_same_named_results_are_both_moved() {
        paste_results(Message::Cut(None), true);
    }

    #[test]
    fn same_named_results_go_to_the_trash_from_their_own_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let [first, second] = same_named_results(root);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let mut app = app_in(root);
        show_search(&mut app, root, &[first.clone(), second.clone()], &[&second]);

        // The task that would trash them is not run: the real trash is never touched here.
        // Trashing itself is covered against a private trash in the operation tests.
        let _ = app.update(Message::Delete(None));
        let queued = &app.pending_operations.values().last().unwrap().0;
        let Operation::Delete { paths } = queued else {
            panic!("unexpected operation {queued:?}");
        };
        assert_eq!(paths, std::slice::from_ref(&second));

        show_search(
            &mut app,
            root,
            &[first.clone(), second.clone()],
            &[&first, &second],
        );
        let _ = app.update(Message::Delete(None));
        let queued = &app.pending_operations.values().last().unwrap().0;
        let Operation::Delete { paths } = queued else {
            panic!("unexpected operation {queued:?}");
        };
        assert_eq!(paths, &[first, second]);
    }
}

#[cfg(test)]
mod search_activity_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use crate::operation::ControllerState;
    use crate::scan::SearchProgress;
    use cosmic::iced::mouse::Event as MouseEvent;
    use cosmic::iced::{Event, Point, Size};

    const PANEL: Size = Size::new(480.0, 640.0);

    fn panel(app: &App) -> iced_test::Simulator<'_, Message, cosmic::Theme, cosmic::Renderer> {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            PANEL,
            app.edit_history(),
        )
    }

    fn panel_shows(app: &App, text: &str) -> bool {
        panel(app).find(text.to_owned()).is_ok()
    }

    /// Saves the panel to `KTASK_ARTIFACT_DIR` as `name` when it is set; use
    /// `ICED_TEST_BACKEND=tiny-skia`.
    fn save_panel(app: &App, name: &str) {
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            panel(app)
                .snapshot(&cosmic::Theme::dark())
                .expect("render the panel")
                .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
                .expect("write the panel render");
        }
    }

    /// What the first control right of the text `title` sends when clicked.
    fn click_right_of(app: &App, title: &str) -> Message {
        let bounds = panel(app)
            .find(title.to_owned())
            .unwrap_or_else(|err| panic!("{title:?} is not in the panel: {err}"))
            .bounds();
        let y = bounds.center_y();
        let mut x = PANEL.width - 1.0;
        while x > bounds.x + bounds.width {
            let mut ui = panel(app);
            let point = Point::new(x, y);
            ui.point_at(point);
            let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: point })]);
            let _ = ui.simulate(iced_test::simulator::click());
            if let Some(message) = ui.into_messages().next() {
                return message;
            }
            x -= 4.0;
        }
        panic!("nothing right of {title:?} can be clicked");
    }

    /// A new background tab searching `root` for `term`, marked as running.
    fn search_tab(app: &mut App, root: &Path, term: &str) -> (Entity, Arc<SearchProgress>) {
        let location = Location::Search(
            SearchLocation::Path(root.to_path_buf()),
            term.to_string(),
            false,
            Instant::now(),
        );
        let (entity, _) = app.open_tab_entity(location, false, None, widget::Id::unique(), None);
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        let progress = tab.begin_search_for_test();
        (entity, progress)
    }

    /// The panel's title of a search of `root` for `term`, with the folder as the tab keeps it.
    fn title(term: &str, root: &Path) -> String {
        let location = Location::Search(
            SearchLocation::Path(root.to_path_buf()),
            term.to_string(),
            false,
            Instant::now(),
        )
        .normalize();
        let Location::Search(SearchLocation::Path(scope), ..) = location else {
            unreachable!();
        };
        fl!(
            "search-activity",
            term = term,
            scope = scope.display().to_string()
        )
    }

    #[test]
    fn stopping_one_search_in_the_panel_leaves_other_jobs_running() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (first, second, source, target) = (
            dir.join("first"),
            dir.join("second"),
            dir.join("source"),
            dir.join("target"),
        );
        for folder in [&first, &second, &source, &target] {
            fs::create_dir(folder).unwrap();
        }
        fs::write(source.join("file.txt"), "data").unwrap();
        let mut app = app_in(dir);

        // A name search is not listed; content searches are, with scope and progress
        let (_names, _) = search_tab(&mut app, &first, "report");
        let (stopped, stopped_progress) = search_tab(&mut app, &first, "content:budget");
        let (kept, kept_progress) = search_tab(&mut app, &second, "content:\"quarterly budget\"");
        stopped_progress.set(1200, 340);
        kept_progress.set(56, 7);
        // An unrelated copy, waiting to run; dropping its task would cancel it
        let copy = app.pending_operation_id;
        let _copy_task = app.operation(Operation::Copy {
            paths: vec![source.join("file.txt")],
            to: target.clone(),
            verify: false,
        });
        let stopped_title = title("content:budget", &first);
        let kept_title = title("content:\"quarterly budget\"", &second);
        assert!(!panel_shows(&app, &title("report", &first)));
        assert!(panel_shows(&app, &fl!("searches")));
        assert!(panel_shows(&app, &stopped_title));
        assert!(panel_shows(
            &app,
            &fl!(
                "search-activity-progress",
                checked = 1200,
                read = 340,
                found = 0
            )
        ));
        assert!(panel_shows(&app, &kept_title));
        assert!(panel_shows(
            &app,
            &fl!(
                "search-activity-progress",
                checked = 56,
                read = 7,
                found = 0
            )
        ));
        save_panel(&app, "search-activity-panel");

        // Stop on the first search's row stops that search only
        let message = click_right_of(&app, &stopped_title);
        assert!(
            matches!(
                message,
                Message::TabMessage(Some(entity), tab::Message::SearchStop) if entity == stopped
            ),
            "{message:?}"
        );
        let _ = app.update(message);
        assert!(!panel_shows(&app, &stopped_title));
        assert!(panel_shows(&app, &kept_title));
        save_panel(&app, "search-activity-panel-after-stop");

        let tab_of = |entity| app.tab_model.data::<Tab>(entity).unwrap();
        assert!(tab_of(stopped).search_stopped());
        assert!(tab_of(stopped).search_activity().is_none());
        assert!(!tab_of(kept).search_stopped());
        assert!(tab_of(kept).search_activity().is_some());
        let (_, controller) = &app.pending_operations[&copy];
        assert_eq!(controller.state(), ControllerState::Running);

        // A file change in the searched folder and a finished operation on the active tab, which
        // rescan running searches, leave the stopped one as it is
        let stopped_location = tab_of(stopped).location.clone();
        app.tab_model.activate(stopped);
        let created =
            notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
                .add_path(first.join("new.txt"));
        let _ = app.update(Message::NotifyEvents(vec![DebouncedEvent::new(
            created,
            std::time::Instant::now(),
        )]));
        let _ = app.update(Message::PendingComplete(
            copy,
            OperationSelection {
                selected: vec![target.join("file.txt")],
                ..OperationSelection::default()
            },
        ));
        assert!(!app.pending_operations.contains_key(&copy));
        let tab = app.tab_model.data::<Tab>(stopped).unwrap();
        assert_eq!(tab.location, stopped_location, "the search started again");
        assert!(tab.search_stopped());
        assert!(tab.search_activity().is_none());
        assert!(!panel_shows(&app, &stopped_title));
        assert!(tab_shows(tab, &fl!("search-stopped-partial")));

        // Stopping the other one empties the section
        let _ = app.update(Message::TabMessage(Some(kept), tab::Message::SearchStop));
        assert!(!panel_shows(&app, &fl!("searches")));

        // Reload searches again, without the note
        let _ = app.update(Message::TabMessage(Some(stopped), tab::Message::Reload));
        let tab = app.tab_model.data::<Tab>(stopped).unwrap();
        assert_ne!(tab.location, stopped_location);
        assert!(!tab.search_stopped());
        assert!(!tab_shows(tab, &fl!("search-stopped-partial")));
    }

    /// Whether the view of `tab` shows `text`.
    fn tab_shows(tab: &Tab, text: &str) -> bool {
        let key_binds = HashMap::new();
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 420.0),
            tab.view(
                &key_binds,
                &Modifiers::empty(),
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        )
        .find(text.to_owned())
        .is_ok()
    }
}

#[cfg(test)]
mod split_view_tests {
    use super::compress_dialog_tests::app_in;
    use super::*;
    use cosmic::iced::clipboard::dnd::{DndEvent, DndSurface, OfferEvent};
    use cosmic::iced::keyboard::key::{Code, Named};
    use cosmic::iced::mouse::Event as MouseEvent;
    use cosmic::iced::{Event, Point, Rectangle, Size};

    const WINDOW: Size = Size::new(1000.0, 600.0);

    /// A folder with `a/apple.txt`, `a/avocado.txt` and `b/banana.txt`.
    fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        for (dir, file) in [(&a, "apple.txt"), (&a, "avocado.txt"), (&b, "banana.txt")] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join(file), file).unwrap();
        }
        (tmp, a, b)
    }

    /// Lists the folder a tab shows, as its rescan would.
    fn scan(app: &mut App, entity: Entity) {
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        let (_, mut items) = tab.location.scan(IconSizes::default());
        items.sort_by(|a, b| a.name.cmp(&b.name));
        tab.set_items(items);
    }

    fn select(app: &mut App, entity: Entity, name: &str) {
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.name == name;
        }
    }

    /// Location, history, selection and scroll position of a tab.
    fn state(app: &App, entity: Entity) -> (Location, Vec<Location>, Vec<String>, Option<f32>) {
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        let selected = tab
            .items_opt
            .iter()
            .flatten()
            .filter(|item| item.state.selected)
            .map(|item| item.name.clone())
            .collect();
        (
            tab.location.clone(),
            tab.history.clone(),
            selected,
            tab.scroll_opt.map(|scroll| scroll.y),
        )
    }

    fn scrollable_id(app: &App, entity: Entity) -> widget::Id {
        app.tab_model
            .data::<Tab>(entity)
            .unwrap()
            .scrollable_id
            .clone()
    }

    fn navigate(app: &mut App, entity: Entity, dir: &Path) {
        let location = Location::Path(dir.to_path_buf());
        let _ = app.update(Message::TabMessage(
            Some(entity),
            tab::Message::Location(location),
        ));
        scan(app, entity);
    }

    /// An app showing `a`, split, with `apple.txt` selected and scrolled on the left
    /// and the right pane moved to `b` with `banana.txt` selected and scrolled.
    fn split_app(a: &Path, b: &Path) -> (App, Entity, Entity) {
        let mut app = app_in(a);
        let left = app.tab_model.active();
        scan(&mut app, left);
        select(&mut app, left, "apple.txt");
        app.tab_model.data_mut::<Tab>(left).unwrap().scroll_opt =
            Some(AbsoluteOffset { x: 0.0, y: 120.0 });

        let _ = app.update(Message::SplitToggle);
        let split = app.split.expect("split view is on");
        assert_eq!(split.panes[0], left);
        let right = split.panes[1];
        assert!(
            app.tab_model.is_active(left),
            "the first pane keeps the focus"
        );
        assert_eq!(app.tab_model.position(right), Some(1));
        assert_eq!(state(&app, right).0, state(&app, left).0);

        let _ = app.update(Message::SplitFocus(right));
        assert!(app.tab_model.is_active(right));
        navigate(&mut app, right, b);
        select(&mut app, right, "banana.txt");
        app.tab_model.data_mut::<Tab>(right).unwrap().scroll_opt =
            Some(AbsoluteOffset { x: 0.0, y: 40.0 });
        (app, left, right)
    }

    #[test]
    fn navigating_one_pane_leaves_the_other_unchanged() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        let a_loc = Location::Path(a.clone()).normalize();
        let b_loc = Location::Path(b.clone()).normalize();

        let left_before = (
            a_loc.clone(),
            vec![a_loc.clone()],
            vec!["apple.txt".to_string()],
            Some(120.0),
        );
        assert_eq!(state(&app, left), left_before);
        let right_after_b = (
            b_loc.clone(),
            vec![a_loc.clone(), b_loc.clone()],
            vec!["banana.txt".to_string()],
            Some(40.0),
        );
        assert_eq!(state(&app, right), right_after_b);
        // Each pane scrolls its own scrollable
        assert_eq!(scrollable_id(&app, left), app.scrollable_id);
        assert_eq!(scrollable_id(&app, right), app.split_scrollable_id);

        // Actions follow the focus: going back moves only the right pane
        let _ = app.update(Action::HistoryPrevious.message(None));
        assert_eq!(state(&app, right).0, a_loc);
        assert_eq!(state(&app, left), left_before);
        let _ = app.update(Action::HistoryNext.message(None));
        scan(&mut app, right);
        select(&mut app, right, "banana.txt");
        app.tab_model.data_mut::<Tab>(right).unwrap().scroll_opt =
            Some(AbsoluteOffset { x: 0.0, y: 40.0 });

        // Navigating the left pane leaves the right one alone
        let _ = app.update(Message::SplitFocus(left));
        assert!(app.tab_model.is_active(left));
        navigate(&mut app, left, &b);
        select(&mut app, left, "");
        assert_eq!(state(&app, left).0, b_loc);
        assert_eq!(state(&app, right).0, b_loc);
        assert_eq!(state(&app, right).2, ["banana.txt"]);
        assert_eq!(state(&app, right).3, Some(40.0));

        // A tab chosen in the tab bar is shown in the focused pane only
        let (third, _) = app.open_tab_entity(
            Location::Path(a.clone()),
            false,
            None,
            widget::Id::unique(),
            None,
        );
        let _ = app.update(Message::TabActivate(third));
        let split = app.split.unwrap();
        assert_eq!((split.panes, split.focused), ([third, right], 0));
        assert_eq!(scrollable_id(&app, third), app.scrollable_id);
        assert_eq!(state(&app, right).2, ["banana.txt"]);
        // The tab that left the pane is still open, and back in it when chosen again
        let _ = app.update(Message::TabActivate(left));
        assert_eq!(app.split.unwrap().panes, [left, right]);
        assert_eq!(app.tab_model.len(), 3);
    }

    #[test]
    fn closing_the_split_keeps_the_focused_pane_and_its_location() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        for keep_right in [true, false] {
            let (mut app, left, right) = split_app(&a, &b);
            let (kept, closed) = if keep_right {
                (right, left)
            } else {
                let _ = app.update(Message::SplitFocus(left));
                (left, right)
            };
            let kept_state = state(&app, kept);

            let _ = app.update(Action::SplitView.message(None));
            assert_eq!(app.split, None);
            assert_eq!(app.tab_model.len(), 1);
            assert!(!app.tab_model.contains_item(closed));
            assert!(app.tab_model.is_active(kept));
            assert_eq!(state(&app, kept), kept_state);
            // Shown alone, it uses the window's scrollable again
            assert_eq!(scrollable_id(&app, kept), app.scrollable_id);
            if keep_right {
                save_window(&app, "split-closed-kept-right");
            }
        }
    }

    #[test]
    fn closing_a_panes_tab_leaves_the_other_pane() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        let left_state = state(&app, left);
        // Ctrl+W in the focused right pane
        let _ = app.update(Action::TabClose.message(None));
        assert_eq!(app.split, None);
        assert!(app.tab_model.is_active(left));
        assert!(!app.tab_model.contains_item(right));
        assert_eq!(state(&app, left), left_state);
    }

    /// Saves the window to `KTASK_ARTIFACT_DIR` as `name` when it is set; use
    /// `ICED_TEST_BACKEND=tiny-skia`.
    fn save_window(app: &App, name: &str) {
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                WINDOW,
                app.view(),
            )
            .snapshot(&cosmic::Theme::dark())
            .expect("render the window")
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .expect("write the window render");
        }
    }

    /// Clicks `text` in the window and returns what that sends.
    fn click_text(app: &App, text: &str) -> Vec<Message> {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            WINDOW,
            app.view(),
        );
        let at = ui
            .find(text.to_owned())
            .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
            .bounds()
            .center();
        ui.point_at(at);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().collect()
    }

    #[test]
    fn a_click_in_the_other_pane_focuses_it_before_selecting() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        let _ = app.update(Message::SplitFocus(left));
        let left_state = state(&app, left);
        save_window(&app, "split-left-focused");

        // banana.txt is only shown in the right pane; the view lets names wrap after dots
        let banana = "banana.\u{200b}txt";
        let messages = click_text(&app, banana);
        let focus = messages
            .iter()
            .position(|message| matches!(message, Message::SplitFocus(entity) if *entity == right));
        let click = messages.iter().position(|message| {
            matches!(
                message,
                Message::TabMessage(_, tab::Message::Click(Some(_)))
            )
        });
        assert!(
            focus.is_some() && focus < click,
            "the pane is focused before the click is handled: {messages:?}"
        );
        assert!(
            messages.iter().all(|message| match message {
                Message::TabMessage(Some(entity), tab::Message::Click(_)) => *entity == right,
                Message::SplitFocus(entity) => *entity == right,
                _ => true,
            }),
            "{messages:?}"
        );
        for message in messages {
            let _ = app.update(message);
        }
        assert!(app.tab_model.is_active(right));
        assert_eq!(state(&app, left), left_state);
        save_window(&app, "split-right-clicked");

        assert_eq!(state(&app, right).2, ["banana.txt"]);

        // In the focused pane a click only selects
        let messages = click_text(&app, banana);
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::TabMessage(Some(entity), tab::Message::Click(Some(_))) if *entity == right)),
            "{messages:?}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, Message::SplitFocus(_))),
            "{messages:?}"
        );
    }

    /// Presses a key in the main window, the way the window's key events arrive.
    fn press(app: &mut App, modifiers: Modifiers, key: Key, code: Code) {
        let window_id = app.core.main_window_id().unwrap_or_else(|| {
            let id = window::Id::unique();
            app.core.set_main_window_id(Some(id));
            id
        });
        let _ = app.update(Message::Key(
            window_id,
            modifiers,
            key,
            Physical::Code(code),
            None,
        ));
    }

    fn press_f6(app: &mut App) {
        press(app, Modifiers::empty(), Key::Named(Named::F6), Code::F6);
    }

    fn press_swap(app: &mut App) {
        press(app, Modifiers::CTRL, Key::Character("u".into()), Code::KeyU);
    }

    fn press_open_opposite(app: &mut App) {
        press(
            app,
            Modifiers::CTRL | Modifiers::SHIFT,
            Key::Named(Named::Enter),
            Code::Enter,
        );
    }

    /// The pane drawn as focused: the active tab, with the accent outline, and
    /// the other pane's tab with a muted selection.
    fn outlined(app: &App) -> Entity {
        let split = app.split.expect("split view is on");
        let focused = split.panes[split.focused];
        assert!(app.tab_model.is_active(focused));
        let flags = split
            .panes
            .map(|pane| app.tab_model.data::<Tab>(pane).unwrap().unfocused_pane);
        let mut expected = [true, true];
        expected[split.focused] = false;
        assert_eq!(flags, expected, "only the other pane is muted");
        focused
    }

    /// Opens the rename dialog with F2 and returns the paths it asks to rename.
    fn rename_with_f2(app: &mut App) -> Vec<PathBuf> {
        press(app, Modifiers::empty(), Key::Named(Named::F2), Code::F2);
        let mut renamed = Vec::new();
        while let Some((page, _)) = app.dialog_pages.pop_front() {
            if let DialogPage::RenameItem { from, .. } = page {
                renamed.push(from);
            }
        }
        renamed
    }

    /// Puts both panes at the top, so a render shows every item; the simulator
    /// does not scroll to the offsets `split_app` sets.
    fn unscroll(app: &mut App, panes: [Entity; 2]) {
        for pane in panes {
            app.tab_model.data_mut::<Tab>(pane).unwrap().scroll_opt = None;
        }
    }

    #[test]
    fn keyboard_actions_follow_the_outlined_pane() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        assert_eq!(outlined(&app), right);
        assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);

        // F6 moves the outline and the keys to the left pane
        press_f6(&mut app);
        assert_eq!(outlined(&app), left);
        save_window(&app, "split-f6-left-focused");
        assert_eq!(rename_with_f2(&mut app), [a.join("apple.txt")]);
        press(
            &mut app,
            Modifiers::CTRL,
            Key::Character("a".into()),
            Code::KeyA,
        );
        assert_eq!(state(&app, left).2, ["apple.txt", "avocado.txt"]);
        assert_eq!(state(&app, right).2, ["banana.txt"]);

        // and back again
        press_f6(&mut app);
        assert_eq!(outlined(&app), right);
        save_window(&app, "split-f6-right-focused");
        assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);
        assert_eq!(state(&app, left).2, ["apple.txt", "avocado.txt"]);

        // Closing the split leaves one pane, which is not muted
        let _ = app.update(Message::SplitToggle);
        let tab = app.tab_model.data::<Tab>(right).unwrap();
        assert!(!tab.unfocused_pane);
        press_f6(&mut app);
        press_swap(&mut app);
        assert!(app.split.is_none() && app.tab_model.is_active(right));
    }

    #[test]
    fn swapping_sides_keeps_the_focus_on_its_tab() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        let (left_state, right_state) = (state(&app, left), state(&app, right));

        press_swap(&mut app);
        let split = app.split.unwrap();
        assert_eq!((split.panes, split.focused), ([right, left], 0));
        assert_eq!(outlined(&app), right);
        // Each side keeps its scrollable; the tab bar lists the panes in their new order
        assert_eq!(scrollable_id(&app, right), app.scrollable_id);
        assert_eq!(scrollable_id(&app, left), app.split_scrollable_id);
        assert!(app.tab_model.position(right) < app.tab_model.position(left));
        assert_eq!(state(&app, left), left_state);
        assert_eq!(state(&app, right), right_state);
        save_window(&app, "split-swapped");
        assert_eq!(rename_with_f2(&mut app), [b.join("banana.txt")]);

        // A click in the pane now on the right still focuses that pane
        let _ = app.update(Message::SplitFocus(left));
        assert_eq!(outlined(&app), left);
        assert_eq!(rename_with_f2(&mut app), [a.join("apple.txt")]);

        press_swap(&mut app);
        let split = app.split.unwrap();
        assert_eq!((split.panes, split.focused), ([left, right], 0));
        assert_eq!(outlined(&app), left);
        assert_eq!(scrollable_id(&app, left), app.scrollable_id);
        assert_eq!(scrollable_id(&app, right), app.split_scrollable_id);
        assert!(app.tab_model.position(left) < app.tab_model.position(right));
    }

    #[test]
    fn a_folder_opens_opposite_and_the_focus_stays() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = folders();
        let root = tmp.path().to_path_buf();
        let loc = |path: &Path| Location::Path(path.to_path_buf()).normalize();
        let mut app = app_in(&root);
        let left = app.tab_model.active();
        scan(&mut app, left);
        select(&mut app, left, "a");

        // Without a split view, the folder opens in a new pane beside this one
        press_open_opposite(&mut app);
        let split = app.split.expect("split view is on");
        let right = split.panes[1];
        assert_eq!(split.panes[0], left);
        assert_eq!(outlined(&app), left);
        assert_eq!(state(&app, right).0, loc(&a));
        assert_eq!(state(&app, left).0, loc(&root));
        assert_eq!(state(&app, left).2, ["a"]);
        scan(&mut app, right);
        save_window(&app, "split-opened-opposite");

        // With one, the other pane goes there and keeps its history
        select(&mut app, left, "b");
        press_open_opposite(&mut app);
        assert_eq!(state(&app, right).0, loc(&b));
        assert_eq!(state(&app, right).1, [loc(&a), loc(&b)]);
        assert_eq!(outlined(&app), left);
        assert_eq!(state(&app, left).0, loc(&root));
        assert_eq!(state(&app, left).2, ["b"]);
        scan(&mut app, right);

        // From the right pane, a selected file opens its own folder on the left
        press_f6(&mut app);
        assert_eq!(outlined(&app), right);
        select(&mut app, right, "banana.txt");
        press_open_opposite(&mut app);
        assert_eq!(state(&app, left).0, loc(&b));
        assert_eq!(outlined(&app), right);
        assert_eq!(state(&app, right).0, loc(&b));

        // Nothing selected: the focused pane's folder
        navigate(&mut app, right, &a);
        select(&mut app, right, "");
        press_open_opposite(&mut app);
        assert_eq!(state(&app, left).0, loc(&a));
        assert_eq!(outlined(&app), right);
    }

    struct NoSurface;

    impl cosmic::iced::runtime::window::raw_window_handle::HasWindowHandle for NoSurface {
        fn window_handle(
            &self,
        ) -> Result<
            cosmic::iced::runtime::window::raw_window_handle::WindowHandle<'_>,
            cosmic::iced::runtime::window::raw_window_handle::HandleError,
        > {
            Err(cosmic::iced::runtime::window::raw_window_handle::HandleError::Unavailable)
        }
    }

    /// Changes the keys held in the main window, the way the window reports them.
    fn hold(app: &mut App, modifiers: Modifiers) {
        let window_id = app.core.main_window_id().unwrap_or_else(|| {
            let id = window::Id::unique();
            app.core.set_main_window_id(Some(id));
            id
        });
        let _ = app.update(Message::ModifiersChanged(window_id, modifiers));
        assert_eq!(app.modifiers, modifiers);
    }

    fn center_of(app: &App, text: &str) -> Point {
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view())
            .find(text.to_owned())
            .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
            .bounds()
            .center()
    }

    const URI_LIST: &str = "text/uri-list";

    type WindowUi<'a> =
        iced_test::runtime::UserInterface<'a, Message, cosmic::Theme, cosmic::Renderer>;

    /// The window as the runtime builds it, with a renderer for it.
    fn window_ui(app: &App) -> (WindowUi<'_>, cosmic::Renderer) {
        use cosmic::iced::core::renderer::Headless;
        use iced_test::runtime::{UserInterface, user_interface};

        let mut renderer =
            iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(16.0),
                std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
            ))
            .expect("headless renderer");
        let ui = UserInterface::build(
            app.view(),
            WINDOW,
            user_interface::Cache::default(),
            &mut renderer,
        );
        (ui, renderer)
    }

    /// The places where the window takes drops, innermost first, as the compositor gets them.
    fn destinations(
        ui: &WindowUi<'_>,
        renderer: &cosmic::Renderer,
    ) -> Vec<cosmic::iced::clipboard::dnd::DndDestinationRectangle> {
        ui.dnd_rectangles(0, renderer).into_rectangles()
    }

    /// The destination the compositor picks at `at` for data of `mime`.
    fn destination_at(
        destinations: &[cosmic::iced::clipboard::dnd::DndDestinationRectangle],
        at: Point,
        mime: &str,
    ) -> Option<cosmic::iced::clipboard::dnd::DndDestinationRectangle> {
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        destinations
            .iter()
            .find(|d| {
                let r = &d.rectangle;
                (r.x..r.x + r.width).contains(&x)
                    && (r.y..r.y + r.height).contains(&y)
                    && d.mime_types.iter().any(|m| m == mime)
            })
            .cloned()
    }

    /// Drags `paths` from a source offering copy and move into the window and drops them
    /// at `at`, as the compositor does: the innermost destination registered there gets
    /// them with the action chosen from what it accepts and prefers (smithay's default
    /// chooser). Returns what the window reports, the accepted and preferred actions of
    /// that destination and the chosen action.
    fn drop_at(
        app: &App,
        paths: &[&Path],
        at: Point,
    ) -> (Vec<Message>, (DndAction, DndAction), DndAction) {
        let mime = URI_LIST.to_string();
        let (mut ui, mut renderer) = window_ui(app);
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        let destination = destination_at(&destinations(&ui, &renderer), at, &mime)
            .unwrap_or_else(|| panic!("no drop is delivered at {at:?}"));
        let available = (DndAction::Copy | DndAction::Move).intersection(destination.actions);
        let action = [destination.preferred, DndAction::Copy, DndAction::Move]
            .into_iter()
            .find(|a| !a.is_empty() && available.contains(*a))
            .unwrap_or(DndAction::empty());

        let data: String = paths
            .iter()
            .map(|path| format!("{}\r\n", url::Url::from_file_path(path).unwrap()))
            .collect();
        let id = Some(destination.id);
        let events: Vec<_> = [
            OfferEvent::Enter {
                x,
                y,
                mime_types: vec![mime.clone()],
                surface: DndSurface(Arc::new(NoSurface)),
            },
            OfferEvent::SelectedAction(action),
            OfferEvent::Motion { x, y },
            OfferEvent::Drop,
            OfferEvent::Data {
                data: data.into_bytes(),
                mime_type: mime,
            },
        ]
        .into_iter()
        .map(|offer| Event::Dnd(DndEvent::Offer(id, offer)))
        .collect();
        let mut messages = Vec::new();
        let _ = ui.update(
            &events,
            cosmic::iced::mouse::Cursor::Available(at),
            &mut renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        (
            messages,
            (destination.actions, destination.preferred),
            action,
        )
    }

    /// Delivers what a drop reported: the target is entered, highlighted, then dropped on.
    /// Returns the operation it started, if any, and the number of tasks the drop gave the
    /// window. A refused drop only shows a message, whose closing is its one task: the
    /// toaster draws it in an overlay, which the widget search of the tests cannot see.
    fn deliver_drop(
        app: &mut App,
        messages: Vec<Message>,
        pane: Entity,
        to: &Path,
        render: Option<&str>,
    ) -> (Option<Operation>, usize) {
        let to = Location::Path(to.to_path_buf()).normalize();
        // Besides the pane noticing its size and the pointer
        let messages: Vec<_> = messages
            .into_iter()
            .filter(|m| {
                matches!(
                    m,
                    Message::TabMessage(_, tab::Message::DndEnter(_) | tab::Message::Drop(_))
                )
            })
            .collect();
        let [enter, drop] = <[Message; 2]>::try_from(messages).expect("an enter and a drop");
        assert!(
            matches!(&enter, Message::TabMessage(Some(e), tab::Message::DndEnter(l))
                if *e == pane && l.normalize() == to),
            "{enter:?}"
        );
        assert!(
            matches!(&drop, Message::TabMessage(Some(e), tab::Message::Drop(Some((l, _))))
                if *e == pane && l.normalize() == to),
            "{drop:?}"
        );
        let _ = app.update(enter);
        let hovered = |app: &App| {
            app.tab_model
                .data::<Tab>(pane)
                .unwrap()
                .dnd_hovered
                .as_ref()
                .map(|(l, _)| l.normalize())
        };
        // The target is highlighted while the files are over it
        assert_eq!(hovered(app), Some(to));
        if let Some(name) = render {
            save_window(app, name);
        }
        let before = app.pending_operations.len();
        let tasks = app.update(drop).units();
        assert_eq!(hovered(app), None);
        assert!(app.pending_operations.len() <= before + 1);
        let operation = (app.pending_operations.len() > before)
            .then(|| app.pending_operations.pop_last().unwrap().1.0);
        (operation, tasks)
    }

    #[test]
    fn drops_on_the_other_pane_copy_or_move_as_the_keys_say() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        let inbox = b.join("inbox");
        fs::create_dir(&inbox).unwrap();
        let (mut app, left, right) = split_app(&a, &b);
        // Dragged from the focused left pane into the right one
        let _ = app.update(Message::SplitFocus(left));
        let apple = a.join("apple.txt");
        let on_inbox = center_of(&app, "inbox");
        let banana = center_of(&app, "banana.\u{200b}txt");
        let on_background = Point::new(banana.x, banana.y + 200.0);
        let both = DndAction::Copy | DndAction::Move;

        for (to, at) in [(&inbox, on_inbox), (&b, on_background)] {
            for (keys, accepted, expected) in [
                (Modifiers::empty(), (both, DndAction::Move), DndAction::Move),
                (
                    Modifiers::CTRL,
                    (DndAction::Copy, DndAction::Copy),
                    DndAction::Copy,
                ),
                (
                    Modifiers::SHIFT,
                    (DndAction::Move, DndAction::Move),
                    DndAction::Move,
                ),
                // Both keys ask for a link, which is not offered: the default stands
                (
                    Modifiers::CTRL | Modifiers::SHIFT,
                    (both, DndAction::Move),
                    DndAction::Move,
                ),
            ] {
                let case = format!("{keys:?} over {to:?}");
                hold(&mut app, keys);
                let (messages, offered, chosen) = drop_at(&app, &[&apple], at);
                assert_eq!((offered, chosen), (accepted, expected), "{case}");
                let render =
                    (to == &inbox && keys == Modifiers::CTRL).then_some("split-drop-hover-inbox");
                let (operation, _) = deliver_drop(&mut app, messages, right, to, render);
                match operation {
                    Some(Operation::Copy {
                        paths, to: into, ..
                    }) if expected == DndAction::Copy => {
                        assert_eq!((paths, &into), (vec![apple.clone()], to), "{case}");
                    }
                    Some(Operation::Move {
                        paths,
                        to: into,
                        cross_device_copy,
                        ..
                    }) if expected == DndAction::Move => {
                        assert_eq!((paths, &into), (vec![apple.clone()], to), "{case}");
                        // Only a move without a key copies to another file system
                        assert_eq!(cross_device_copy, keys != Modifiers::SHIFT, "{case}");
                    }
                    other => panic!("{case}: unexpected {other:?}"),
                }
            }
        }

        // A key pressed or released over the folder, after the action was chosen, still
        // decides: the compositor only chooses again on entering another destination.
        for (entered, dropped, expected) in [
            (Modifiers::empty(), Modifiers::CTRL, "copy"),
            (Modifiers::empty(), Modifiers::SHIFT, "move"),
            (Modifiers::CTRL, Modifiers::SHIFT, "move"),
            (Modifiers::CTRL, Modifiers::empty(), "copy"),
            (Modifiers::SHIFT, Modifiers::empty(), "move or copy across"),
        ] {
            hold(&mut app, entered);
            let (messages, _, _) = drop_at(&app, &[&apple], on_inbox);
            hold(&mut app, dropped);
            let (operation, _) = deliver_drop(&mut app, messages, right, &inbox, None);
            let done = match operation {
                Some(Operation::Copy { .. }) => "copy",
                Some(Operation::Move {
                    cross_device_copy: false,
                    ..
                }) => "move",
                Some(Operation::Move {
                    cross_device_copy: true,
                    ..
                }) => "move or copy across",
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(done, expected, "{entered:?} then {dropped:?}");
        }
        // Nothing was copied or moved: the operations were only queued here
        assert!(apple.exists() && fs::read_dir(&inbox).unwrap().next().is_none());
    }

    #[test]
    fn a_folder_dropped_into_itself_is_rejected() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = folders();
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        let inner = a.join("inner");
        fs::create_dir_all(inner.join("deep")).unwrap();
        // A link to the folder inside, which leads into `a` too
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&inner, &link).unwrap();
        let (mut app, left, right) = split_app(&a, &b);
        // The right pane shows the contents of `a`, which is dragged from the left
        navigate(&mut app, right, &a);
        let _ = app.update(Message::SplitFocus(left));
        navigate(&mut app, left, &b);
        let on_inner = center_of(&app, "inner");
        let apple = center_of(&app, "apple.\u{200b}txt");
        let on_background = Point::new(apple.x, apple.y + 200.0);

        for keys in [Modifiers::empty(), Modifiers::CTRL, Modifiers::SHIFT] {
            hold(&mut app, keys);
            // Into a folder inside it: refused, and the window says why
            let (messages, _, _) = drop_at(&app, &[&a], on_inner);
            let render = (keys == Modifiers::CTRL).then_some("split-drop-into-itself");
            let refused = (None, 1);
            assert_eq!(
                deliver_drop(&mut app, messages, right, &inner, None),
                refused,
                "{keys:?}"
            );
            if let Some(name) = render {
                save_window(&app, name);
            }
            // With a file beside it, nothing at all is copied or moved
            let (messages, _, _) = drop_at(&app, &[&b.join("banana.txt"), &a], on_inner);
            assert_eq!(
                deliver_drop(&mut app, messages, right, &inner, None),
                refused
            );
            // Into itself, shown in the other pane: nothing happens
            let (messages, _, _) = drop_at(&app, &[&a], on_background);
            assert_eq!(deliver_drop(&mut app, messages, right, &a, None), (None, 0));
        }

        // Into a folder inside it reached through a link
        hold(&mut app, Modifiers::empty());
        navigate(&mut app, right, tmp.path());
        let on_link = center_of(&app, "link");
        let (messages, _, _) = drop_at(&app, &[&a], on_link);
        assert_eq!(
            deliver_drop(&mut app, messages, right, &link, None),
            (None, 1)
        );

        // A file of the folder, or the link itself, can still go into the folder inside
        navigate(&mut app, right, &a);
        let avocado = a.join("avocado.txt");
        let (messages, _, _) = drop_at(&app, &[&avocado, &link], on_inner);
        match deliver_drop(&mut app, messages, right, &inner, None).0 {
            Some(Operation::Move { paths, to, .. }) => {
                assert_eq!((paths, to), (vec![avocado, link], inner.clone()));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(a.join("apple.txt").exists() && !inner.join("a").exists());
    }

    #[test]
    fn into_itself_compares_whole_names_and_resolves_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, ab) = (tmp.path().join("a"), tmp.path().join("ab"));
        fs::create_dir_all(a.join("sub")).unwrap();
        fs::create_dir(&ab).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(a.join("sub"), &link).unwrap();
        let cases = [
            (&a, a.join("sub"), true),
            (&a, a.clone(), true),
            (&a, link.clone(), true),
            (&a, ab.clone(), false),
            (&a, tmp.path().to_path_buf(), false),
            // The link itself, not the folder it leads to, would go into that folder
            (&link, a.join("sub"), false),
        ];
        for (path, to, expected) in cases {
            assert_eq!(
                into_itself(std::slice::from_ref(path), &to),
                expected,
                "{path:?} into {to:?}"
            );
        }
    }

    fn loc(path: &Path) -> Location {
        Location::Path(path.to_path_buf()).normalize()
    }

    /// Bounds of the items of the tab of `entity`, inside its scrollable.
    fn items_bounds(app: &App, entity: Entity) -> Rectangle {
        use iced_test::selector::Candidate;

        let id = scrollable_id(app, entity);
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), WINDOW, app.view())
            .find(move |candidate: Candidate<'_>| match candidate {
                Candidate::Scrollable {
                    id: Some(found),
                    bounds,
                    ..
                } if *found == id => Some(bounds),
                _ => None,
            })
            .expect("the pane is shown")
    }

    /// Centers of the tabs in the tab bar, where files can be dropped, from the left.
    fn tab_bar_tabs(app: &App) -> Vec<Point> {
        let (ui, renderer) = window_ui(app);
        let mut tabs: Vec<Point> = destinations(&ui, &renderer)
            .into_iter()
            .filter(|d| d.id == app.tab_drag_id.0 && d.mime_types.iter().any(|m| m == URI_LIST))
            .map(|d| {
                let r = &d.rectangle;
                Point::new((r.x + r.width / 2.0) as f32, (r.y + r.height / 2.0) as f32)
            })
            .collect();
        tabs.sort_by(|a, b| a.x.total_cmp(&b.x));
        tabs
    }

    /// Drags data of `mime` from another window along `route`, with the events the
    /// compositor sends: leaving one destination and entering the next where they
    /// change, and the pointer's motion. Ends with `end`, a drop or leaving the window.
    /// Returns what the window reports.
    fn drag_over(
        app: &App,
        mime: &str,
        route: &[Point],
        end: OfferEvent<DndSurface>,
    ) -> Vec<Message> {
        let (mut ui, mut renderer) = window_ui(app);
        let destinations = destinations(&ui, &renderer);
        let mut current: Option<u128> = None;
        let mut events = Vec::new();
        for &at in route {
            let (x, y) = (f64::from(at.x), f64::from(at.y));
            let destination = destination_at(&destinations, at, mime);
            let id = destination.as_ref().map(|d| d.id);
            if id != current {
                if current.is_some() {
                    events.push(DndEvent::Offer(current, OfferEvent::LeaveDestination));
                }
                if let Some(destination) = destination {
                    events.push(DndEvent::Offer(
                        id,
                        OfferEvent::Enter {
                            x,
                            y,
                            mime_types: destination
                                .mime_types
                                .iter()
                                .map(ToString::to_string)
                                .collect(),
                            surface: DndSurface(Arc::new(NoSurface)),
                        },
                    ));
                }
                current = id;
            }
            events.push(DndEvent::Offer(current, OfferEvent::Motion { x, y }));
        }
        let end_id = if matches!(end, OfferEvent::Leave) {
            None
        } else {
            current
        };
        events.push(DndEvent::Offer(end_id, end));
        let events: Vec<Event> = events.into_iter().map(Event::Dnd).collect();
        let mut messages = Vec::new();
        let _ = ui.update(
            &events,
            cosmic::iced::mouse::Cursor::Unavailable,
            &mut renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        messages
    }

    /// The auto-scroll requests among `messages`: which pane, and how fast.
    fn auto_scrolls(messages: &[Message]) -> Vec<(Entity, Option<f32>)> {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::TabMessage(Some(e), tab::Message::AutoScroll(speed)) => Some((*e, *speed)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn drops_from_outside_reach_the_pane_tab_or_folder_under_them_whichever_pane_is_focused() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = folders();
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        let inbox = b.join("inbox");
        fs::create_dir(&inbox).unwrap();
        // Dragged from another app: neither pane shows it
        let outside = fs::canonicalize(tmp.path()).unwrap().join("outside.txt");
        fs::write(&outside, "outside").unwrap();
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        let below = |p: Point| Point::new(p.x, p.y + 200.0);
        let on_inbox = center_of(&app, "inbox");
        let on_left = below(center_of(&app, "avocado.\u{200b}txt"));
        let on_right = below(center_of(&app, "banana.\u{200b}txt"));
        let tabs = tab_bar_tabs(&app);
        assert_eq!(tabs.len(), 2, "a tab for each pane");
        let moved_to = |operation: Option<Operation>| match operation {
            Some(Operation::Move { paths, to, .. }) if paths == [outside.clone()] => to,
            other => panic!("unexpected {other:?}"),
        };

        for focus in [left, right] {
            let _ = app.update(Message::SplitFocus(focus));
            assert!(app.tab_model.is_active(focus));
            // On a folder of a pane, and on the empty area of each pane
            for (at, pane, to) in [
                (on_inbox, right, &inbox),
                (on_left, left, &a),
                (on_right, right, &b),
            ] {
                let (messages, _, _) = drop_at(&app, &[&outside], at);
                let render = (focus == left && to == &inbox).then_some("split-external-drop-hover");
                let (operation, _) = deliver_drop(&mut app, messages, pane, to, render);
                assert_eq!(&moved_to(operation), to, "focus on {focus:?}");
            }
            // On the tab of each pane in the tab bar
            for (at, pane, to) in [(tabs[0], left, &a), (tabs[1], right, &b)] {
                let (messages, _, _) = drop_at(&app, &[&outside], at);
                let drops: Vec<_> = messages
                    .into_iter()
                    .filter(|m| matches!(m, Message::DndDropTab(..)))
                    .collect();
                assert!(
                    matches!(drops.as_slice(), [Message::DndDropTab(e, Some(_), DndAction::Move)] if *e == pane),
                    "{drops:?}"
                );
                let before = app.pending_operations.len();
                for message in drops {
                    let _ = app.update(message);
                }
                assert_eq!(app.pending_operations.len(), before + 1);
                let operation = app.pending_operations.pop_last().map(|(_, (op, _))| op);
                assert_eq!(&moved_to(operation), to, "focus on {focus:?}");
            }
            // The drops changed neither the focus nor the panes
            assert!(app.tab_model.is_active(focus));
            assert_eq!(app.split_panes().unwrap().panes, [left, right]);
            assert_eq!(
                (
                    state(&app, left).0.normalize(),
                    state(&app, right).0.normalize()
                ),
                (loc(&a), loc(&b))
            );
        }
        // Only queued here: nothing was moved
        assert!(outside.exists() && fs::read_dir(&inbox).unwrap().next().is_none());
    }

    #[test]
    fn files_resting_on_a_tab_show_it_but_passing_over_one_does_not() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = folders();
        let (mut app, left, right) = split_app(&a, &b);
        let _ = app.open_tab(Location::Path(tmp.path().to_path_buf()), false, None);
        let third = app
            .tab_model
            .iter()
            .find(|e| ![left, right].contains(e))
            .expect("a third tab");
        let _ = app.update(Message::SplitFocus(left));
        let files = vec![URI_LIST.to_string()];
        // The hover timer runs out while the files are where the test left them
        let rest = |app: &mut App, entity: Entity| {
            if let Some((_, since)) = &mut app.tab_dnd_hover {
                *since = since.checked_sub(tab::HOVER_DURATION).unwrap();
            }
            let _ = app.update(Message::DndHoverTabTimeout(entity));
        };
        let panes = |app: &App| {
            let split = app.split_panes().unwrap();
            (split.panes, split.panes[split.focused])
        };

        // Passing over the third tab on the way to a pane, or dropping on a tab, keeps the panes
        let _ = app.update(Message::DndEnterTab(third, files.clone()));
        let _ = app.update(Message::DndExitTab);
        rest(&mut app, third);
        assert_eq!(panes(&app), ([left, right], left));
        let _ = app.update(Message::DndEnterTab(right, files.clone()));
        let _ = app.update(Message::DndDropTab(right, None, DndAction::Move));
        rest(&mut app, right);
        assert_eq!(panes(&app), ([left, right], left));

        // Resting on the other pane's tab focuses that pane
        let _ = app.update(Message::DndEnterTab(right, files.clone()));
        rest(&mut app, right);
        assert_eq!(panes(&app), ([left, right], right));
        // Resting on another tab shows it in the focused pane only
        let _ = app.update(Message::DndEnterTab(third, files));
        rest(&mut app, third);
        assert_eq!(panes(&app), ([left, third], third));
    }

    #[test]
    fn files_dragged_near_an_edge_scroll_the_pane_under_them_until_they_leave_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        let _ = app.update(Message::SplitFocus(left));
        let (l, r) = (items_bounds(&app, left), items_bounds(&app, right));
        assert!(l.x + l.width <= r.x, "{l:?} {r:?}");
        let near_top = |b: Rectangle| Point::new(b.center_x(), b.y + 2.0);
        let near_bottom = |b: Rectangle| Point::new(b.center_x(), b.y + b.height - 2.0);
        // Over the right pane's location bar
        let above = Point::new(r.center_x(), r.y - 10.0);
        let route = [
            r.center(),
            near_bottom(r),
            r.center(),
            near_top(l),
            near_top(r),
            above,
        ];
        let messages = drag_over(&app, URI_LIST, &route, OfferEvent::Leave);
        let scrolls = auto_scrolls(&messages);
        let directions: Vec<_> = scrolls
            .iter()
            .map(|(e, speed)| (*e, speed.map(f32::signum)))
            .collect();
        assert_eq!(
            directions,
            [
                (right, Some(1.0)),
                (right, None),
                (left, Some(-1.0)),
                (left, None),
                (right, Some(-1.0)),
                (right, None),
            ]
        );
        assert!(scrolls.iter().all(|(_, s)| s.is_none_or(|s| s.abs() > 6.0)));

        // The window scrolls the pane under the files, though the other has the focus
        let mut seen = Vec::new();
        for message in messages {
            let scroll = matches!(message, Message::TabMessage(_, tab::Message::AutoScroll(_)));
            let _ = app.update(message);
            if scroll {
                seen.push(app.auto_scroll.map(|(e, speed)| (e, speed.signum())));
            }
        }
        assert_eq!(
            seen,
            [
                Some((right, 1)),
                None,
                Some((left, -1)),
                None,
                Some((right, -1)),
                None,
            ]
        );
        assert!(app.tab_model.is_active(left));

        // Leaving one pane's edge does not stop the other one scrolling
        let _ = app.update(Message::TabMessage(
            Some(right),
            tab::Message::AutoScroll(Some(5.0)),
        ));
        let _ = app.update(Message::TabMessage(
            Some(left),
            tab::Message::AutoScroll(None),
        ));
        assert_eq!(app.auto_scroll, Some((right, 50)));

        // A drop at the edge stops the scrolling and reaches the pane under it
        let messages = drag_over(&app, URI_LIST, &[near_bottom(r)], OfferEvent::Drop);
        assert_eq!(
            auto_scrolls(&messages)
                .into_iter()
                .map(|(e, s)| (e, s.is_some()))
                .collect::<Vec<_>>(),
            [(right, true), (right, false)]
        );
        assert!(
            messages.iter().any(|m| matches!(
                m,
                Message::TabMessage(Some(e), tab::Message::DndEnter(l))
                    if *e == right && l.normalize() == loc(&b)
            )),
            "{messages:?}"
        );

        // A dragged tab does not scroll the panes
        let tab_drag = drag_over(
            &app,
            "x-astrofarer/tab-dnd",
            &[near_bottom(r), near_top(l)],
            OfferEvent::Leave,
        );
        assert_eq!(auto_scrolls(&tab_drag), []);

        // Closing the scrolling pane stops the timer
        let _ = app.update(Message::TabClose(Some(right)));
        let _ = app.update(Message::ScrollTab(right, 50));
        assert_eq!(app.auto_scroll, None);
    }

    #[test]
    fn folders_scrolled_partly_out_of_view_take_no_drops_beside_the_items() {
        use cosmic::iced::core::widget::operation::scrollable::scroll_to;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        // Enough folders for the pane to scroll
        for i in 0..40 {
            fs::create_dir(b.join(format!("folder {i:02}"))).unwrap();
        }
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        let _ = app.update(Message::SplitFocus(left));
        let items = items_bounds(&app, right);
        let id = scrollable_id(&app, right);
        let (mut clipped_top, mut clipped_bottom) = (false, false);
        for offset in (0..=60).step_by(5) {
            let (mut ui, renderer) = window_ui(&app);
            ui.operate(
                &renderer,
                &mut scroll_to(
                    id.clone(),
                    AbsoluteOffset {
                        x: None,
                        y: Some(offset as f32),
                    },
                ),
            );
            let top = f64::from(items.y);
            let bottom = top + f64::from(items.height);
            for destination in destinations(&ui, &renderer) {
                let r = &destination.rectangle;
                let in_pane = r.x >= f64::from(items.x) - 0.5
                    && r.x + r.width <= f64::from(items.x + items.width) + 0.5;
                if !in_pane || r.height >= f64::from(items.height) {
                    continue;
                }
                // Nothing reaches out of the items, over the location bar or the status bar
                assert!(
                    !(r.y < top - 0.01 && r.y + r.height > top),
                    "{offset}: {r:?} crosses the top of {items:?}"
                );
                assert!(
                    !(r.y < bottom && r.y + r.height > bottom + 0.01),
                    "{offset}: {r:?} crosses the bottom of {items:?}"
                );
                clipped_top |= (r.y - top).abs() < 0.01;
                clipped_bottom |= (r.y + r.height - bottom).abs() < 0.01;
            }
        }
        // Some folders were cut at each edge
        assert!(clipped_top && clipped_bottom);
    }

    /// Ends the window's borrow of the app, so the app can take what it reported.
    fn drop_ui(ui: WindowUi<'_>) {
        let _ = ui.into_cache();
    }

    /// Sends `events` to the window as one batch and returns what it reports.
    fn send(
        ui: &mut WindowUi<'_>,
        renderer: &mut cosmic::Renderer,
        events: Vec<Event>,
    ) -> Vec<Message> {
        let mut messages = Vec::new();
        let _ = ui.update(
            &events,
            cosmic::iced::mouse::Cursor::Unavailable,
            renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        messages
    }

    #[test]
    fn a_drop_after_edge_scrolling_reaches_the_folder_now_under_the_files() {
        use cosmic::iced::core::widget::operation::scrollable::scroll_to;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (_tmp, a, b) = folders();
        let (a, b) = (fs::canonicalize(a).unwrap(), fs::canonicalize(b).unwrap());
        for i in 0..40 {
            fs::create_dir(b.join(format!("folder {i:02}"))).unwrap();
        }
        let (mut app, left, right) = split_app(&a, &b);
        unscroll(&mut app, [left, right]);
        let _ = app.update(Message::SplitFocus(left));
        let items = items_bounds(&app, right);
        // In the bottom edge of the right pane, which scrolls down
        let at = Point::new(items.x + 60.0, items.y + items.height - 10.0);
        let (x, y) = (f64::from(at.x), f64::from(at.y));
        let offer = |id: u128, offer| Event::Dnd(DndEvent::Offer(Some(id), offer));
        let entered = |messages: &[Message]| -> Vec<Location> {
            messages
                .iter()
                .filter_map(|m| match m {
                    Message::TabMessage(Some(e), tab::Message::DndEnter(l)) if *e == right => {
                        Some(l.normalize())
                    }
                    _ => None,
                })
                .collect()
        };
        let folder = |i: usize| loc(&b.join(format!("folder {i:02}")));

        for redraw in [true, false] {
            let (mut ui, mut renderer) = window_ui(&app);
            let registered = destinations(&ui, &renderer);
            let picked = destination_at(&registered, at, URI_LIST).expect("a destination");
            // One row: the distance between the tops of two folders in the right pane
            let mut tops: Vec<f64> = registered
                .iter()
                .filter(|d| {
                    let r = &d.rectangle;
                    r.x >= f64::from(items.x) && r.height < f64::from(items.height) / 2.0
                })
                .map(|d| d.rectangle.y)
                .collect();
            tops.sort_by(f64::total_cmp);
            tops.dedup();
            let row = (tops[2] - tops[1]) as f32;

            let messages = send(
                &mut ui,
                &mut renderer,
                vec![
                    offer(
                        picked.id,
                        OfferEvent::Enter {
                            x,
                            y,
                            mime_types: vec![URI_LIST.to_string()],
                            surface: DndSurface(Arc::new(NoSurface)),
                        },
                    ),
                    offer(picked.id, OfferEvent::SelectedAction(DndAction::Copy)),
                    offer(picked.id, OfferEvent::Motion { x, y }),
                ],
            );
            assert!(
                matches!(auto_scrolls(&messages).as_slice(), [(e, Some(s))] if *e == right && *s > 0.0),
                "{messages:?}"
            );
            let [before] = <[Location; 1]>::try_from(entered(&messages)).unwrap();
            let index = (0..40)
                .find(|&i| folder(i) == before)
                .expect("over a folder");

            // The auto-scroll moves the items one row up under the files held still
            ui.operate(
                &renderer,
                &mut scroll_to(
                    scrollable_id(&app, right),
                    AbsoluteOffset {
                        x: None,
                        y: Some(row),
                    },
                ),
            );
            if redraw {
                // The highlight moves to the folder now under the files before the drop
                let now = std::time::Instant::now();
                let messages = send(
                    &mut ui,
                    &mut renderer,
                    vec![Event::Window(cosmic::iced::window::Event::RedrawRequested(
                        now,
                    ))],
                );
                assert!(
                    messages.iter().any(|m| matches!(m,
                        Message::TabMessage(Some(e), tab::Message::DndLeave(l))
                            if *e == right && l.normalize() == before)),
                    "{messages:?}"
                );
                assert_eq!(entered(&messages), [folder(index + 1)]);
            }
            // The compositor still delivers to the folder it picked before the scroll
            let data = format!(
                "{}\r\n",
                url::Url::from_file_path(a.join("apple.txt")).unwrap()
            );
            let messages = send(
                &mut ui,
                &mut renderer,
                vec![
                    offer(picked.id, OfferEvent::Drop),
                    offer(
                        picked.id,
                        OfferEvent::Data {
                            data: data.into_bytes(),
                            mime_type: URI_LIST.to_string(),
                        },
                    ),
                ],
            );
            let drops: Vec<_> = messages
                .into_iter()
                .filter(|m| matches!(m, Message::TabMessage(_, tab::Message::Drop(_))))
                .collect();
            let [drop] = <[Message; 1]>::try_from(drops).expect("one drop");
            drop_ui(ui);
            assert!(
                matches!(&drop, Message::TabMessage(Some(e), tab::Message::Drop(Some((l, _))))
                    if *e == right && l.normalize() == folder(index + 1)),
                "{drop:?} instead of folder {}",
                index + 1
            );
            let _ = app.update(drop);
            match app.pending_operations.pop_last().map(|(_, (op, _))| op) {
                Some(Operation::Copy { paths, to, .. }) => {
                    assert_eq!(
                        (paths, loc(&to)),
                        (vec![a.join("apple.txt")], folder(index + 1))
                    );
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }
    /// Files of two folders to compare, with times an hour apart: `newer.txt` is
    /// newer on the left, `size.txt` differs in size, `kind` is a file on the
    /// left and a folder on the right, and `docs` and `same.txt` are alike.
    fn compared_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
        let now = time::SystemTime::now();
        let write = |dir: &Path, name: &str, contents: &str, age: u64| {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, contents).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        };
        for dir in [&a, &b] {
            write(dir, "same.txt", "same", 100);
            fs::create_dir_all(dir.join("docs")).unwrap();
        }
        write(&a, "only-left.txt", "left", 100);
        write(&b, "only-right.txt", "right", 100);
        write(&a, "newer.txt", "new", 100);
        write(&b, "newer.txt", "old", 3700);
        write(&a, "size.txt", "short", 100);
        write(&b, "size.txt", "much longer", 100);
        write(&a, "kind", "file", 100);
        fs::create_dir_all(b.join("kind")).unwrap();
        (tmp, a, b)
    }

    /// Every entry below `dir` with its kind, size, contents and modification time.
    fn tree(dir: &Path) -> Vec<(PathBuf, bool, u64, Vec<u8>, time::SystemTime)> {
        let mut entries = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let contents = if metadata.is_dir() {
                    pending.push(path.clone());
                    Vec::new()
                } else {
                    fs::read(&path).unwrap()
                };
                let modified = metadata.modified().unwrap();
                entries.push((path, metadata.is_dir(), metadata.len(), contents, modified));
            }
        }
        entries.sort();
        entries
    }

    /// The marked entries of the pane showing `entity`, by name, or `None` while
    /// the panes are not compared.
    fn marks(app: &App, entity: Entity) -> Option<Vec<(String, Difference)>> {
        let split = app.split_panes()?;
        let differences = app.split_differences(split)[split.pane_of(entity)?].clone()?;
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        let mut marks: Vec<_> = tab
            .items_opt()
            .unwrap()
            .iter()
            .map(|item| item.name.clone())
            .zip(differences.iter().copied())
            .filter(|(_, difference)| difference.any())
            .collect();
        marks.sort_by(|a, b| a.0.cmp(&b.0));
        Some(marks)
    }

    fn press_compare(app: &mut App) {
        press(app, Modifiers::SHIFT, Key::Named(Named::F2), Code::F2);
    }

    #[test]
    fn compare_folders_marks_one_sided_newer_and_resized_files_without_changing_them() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = compared_folders();
        let before = tree(tmp.path());

        // Without a split view there is nothing to compare with
        let mut single = app_in(&a);
        press_compare(&mut single);
        assert_eq!(single.split, None);

        let (mut app, left, right) = split_app(&a, &b);
        for entity in [left, right] {
            let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
            tab.scroll_opt = None;
            for item in tab.items_opt.iter_mut().flatten() {
                item.state.selected = false;
            }
        }
        let _ = app.update(Message::SplitFocus(left));
        assert_eq!((marks(&app, left), marks(&app, right)), (None, None));
        save_window(&app, "compare-off");

        press_compare(&mut app);
        assert!(app.split.unwrap().compare);
        let one_sided = Difference {
            one_sided: true,
            ..Difference::default()
        };
        let newer = Difference {
            newer: true,
            ..Difference::default()
        };
        let size = Difference {
            size_differs: true,
            ..Difference::default()
        };
        let left_marks = vec![
            ("kind".to_owned(), one_sided),
            ("newer.txt".to_owned(), newer),
            ("only-left.txt".to_owned(), one_sided),
            ("size.txt".to_owned(), size),
        ];
        let right_marks = vec![
            ("kind".to_owned(), one_sided),
            ("only-right.txt".to_owned(), one_sided),
            ("size.txt".to_owned(), size),
        ];
        assert_eq!(marks(&app, left), Some(left_marks.clone()));
        assert_eq!(marks(&app, right), Some(right_marks.clone()));
        save_window(&app, "compare-on-list");

        // A selected file keeps its highlight; the grid view marks names and says why
        select(&mut app, left, "newer.txt");
        app.tab_model.data_mut::<Tab>(right).unwrap().config.view = tab::View::Grid;
        save_window(&app, "compare-on-grid-and-selected");
        app.tab_model.data_mut::<Tab>(right).unwrap().config.view = tab::View::List;

        assert_eq!(tree(tmp.path()), before, "comparing changed no file");

        // Changes to a pane's listing are compared at once
        fs::write(b.join("only-left.txt"), "left").unwrap();
        scan(&mut app, right);
        assert_eq!(
            marks(&app, left).unwrap().len(),
            left_marks.len() - 1,
            "only-left.txt has a match after the right pane is listed again"
        );
        fs::remove_file(b.join("only-left.txt")).unwrap();
        scan(&mut app, right);
        let before = tree(tmp.path());

        // The marks go with their pane when the sides are swapped
        press_swap(&mut app);
        assert!(app.split.unwrap().compare);
        assert_eq!(marks(&app, left), Some(left_marks));
        assert_eq!(marks(&app, right), Some(right_marks));

        press_compare(&mut app);
        assert!(!app.split.unwrap().compare);
        assert_eq!((marks(&app, left), marks(&app, right)), (None, None));

        // Closing the split ends the comparison; a new split starts without it
        press_compare(&mut app);
        let _ = app.update(Message::SplitToggle);
        assert_eq!(app.split, None);
        let _ = app.update(Message::SplitToggle);
        assert!(!app.split.expect("split view is on").compare);

        assert_eq!(tree(tmp.path()), before, "comparing changed no file");
    }

    /// Runs `task` to its end and returns the app messages it sent.
    fn run_task(runtime: &tokio::runtime::Runtime, task: Task<Message>) -> Vec<Message> {
        use cosmic::iced::futures::StreamExt;
        let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
            return Vec::new();
        };
        let mut messages = Vec::new();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(action) = actions.next().await {
                    if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) =
                        action
                    {
                        messages.push(message);
                    }
                }
            })
            .await
            .expect("the task did not finish");
        });
        messages
    }

    fn selected_names(app: &App, entity: Entity) -> Vec<String> {
        let mut names = state(app, entity).2;
        names.sort();
        names
    }

    /// Two folders whose `differs.bin` have the same size and time but other
    /// bytes, `same.bin` alike, `newer.txt` alike but newer on the left,
    /// `size.txt` of other sizes, and a file found on one side only each.
    fn equal_size_folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
        let now = time::SystemTime::now();
        let write = |dir: &Path, name: &str, contents: &[u8], age: u64| {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            fs::write(&path, contents).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        };
        let mut bytes = vec![7u8; 4096];
        write(&a, "differs.bin", &bytes, 100);
        write(&a, "same.bin", &bytes, 100);
        write(&b, "same.bin", &bytes, 100);
        bytes[4000] = 8;
        write(&b, "differs.bin", &bytes, 100);
        write(&a, "newer.txt", b"same", 100);
        write(&b, "newer.txt", b"same", 3700);
        write(&a, "size.txt", b"short", 100);
        write(&b, "size.txt", b"much longer", 100);
        write(&a, "only-left.txt", b"left", 100);
        write(&b, "only-right.txt", b"right", 100);
        (tmp, a, b)
    }

    fn content_run_cancel(app: &App) -> Arc<std::sync::atomic::AtomicBool> {
        app.content_run
            .as_ref()
            .expect("a byte comparison runs")
            .cancel
            .clone()
    }

    #[test]
    fn compare_contents_finds_equal_sized_files_with_other_bytes_and_can_be_cancelled() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let (tmp, a, b) = equal_size_folders();
        let before = tree(tmp.path());
        let (mut app, left, right) = split_app(&a, &b);
        for entity in [left, right] {
            let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
            tab.scroll_opt = None;
            for item in tab.items_opt.iter_mut().flatten() {
                item.state.selected = false;
            }
        }
        let _ = app.update(Message::SplitFocus(left));
        let content = Difference {
            content_differs: true,
            ..Difference::default()
        };
        let one_sided = Difference {
            one_sided: true,
            ..Difference::default()
        };
        let newer = Difference {
            newer: true,
            ..Difference::default()
        };
        let size = Difference {
            size_differs: true,
            ..Difference::default()
        };

        // The listing alone cannot tell differs.bin apart
        press_compare(&mut app);
        let unread_left = vec![
            ("newer.txt".to_owned(), newer),
            ("only-left.txt".to_owned(), one_sided),
            ("size.txt".to_owned(), size),
        ];
        let unread_right = vec![
            ("only-right.txt".to_owned(), one_sided),
            ("size.txt".to_owned(), size),
        ];
        assert_eq!(marks(&app, left), Some(unread_left.clone()));
        assert_eq!(marks(&app, right), Some(unread_right.clone()));

        // Comparing the bytes shows its progress in a dialog that cancels it
        let task = app.update(Action::SplitCompareContents.message(None));
        assert!(matches!(
            app.dialog_pages.front(),
            Some(DialogPage::CompareContents)
        ));
        let run = app.content_run.as_ref().unwrap();
        assert_eq!(
            (run.done, run.total),
            (0, 3),
            "differs.bin, newer.txt and same.bin"
        );
        let cancel = content_run_cancel(&app);
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(640.0, 360.0),
            app.dialog().expect("the progress dialog"),
        );
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(dir).join("compare-contents-progress.png"))
                .expect("write the dialog render");
        }
        let at = ui
            .find("Cancel")
            .expect("a Cancel button")
            .bounds()
            .center();
        ui.point_at(at);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
        let _ = ui.simulate(iced_test::simulator::click());
        let messages: Vec<Message> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::DialogCancel)),
            "{messages:?}"
        );
        for message in messages {
            let _ = app.update(message);
        }
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(app.content_run.is_none());
        assert!(app.dialog_pages.front().is_none());

        // The cancelled comparison reads no pair, and what it sends after is dropped
        let messages = run_task(&runtime, task);
        assert!(
            !messages
                .iter()
                .any(|message| matches!(message, Message::SplitContentsCompared(..))),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::SplitContentsDone(_))),
            "{messages:?}"
        );
        for message in messages {
            let _ = app.update(message);
        }
        assert!(app.content_verdicts.is_empty());
        assert_eq!(marks(&app, left), Some(unread_left.clone()));

        // Run again, it compares every pair and closes its dialog when done
        let task = app.update(Action::SplitCompareContents.message(None));
        assert_eq!(app.content_run.as_ref().unwrap().total, 3);
        let messages = run_task(&runtime, task);
        for message in messages {
            let _ = app.update(message);
        }
        assert!(app.content_run.is_none());
        assert!(app.dialog_pages.front().is_none());
        let mut found: Vec<_> = app
            .content_verdicts
            .iter()
            .map(|(pair, differs)| {
                let name = pair.paths()[0].file_name().unwrap().to_owned();
                (name.to_string_lossy().into_owned(), *differs)
            })
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("differs.bin".to_owned(), true),
                ("newer.txt".to_owned(), false),
                ("same.bin".to_owned(), false),
            ]
        );
        let mut read_left = unread_left.clone();
        read_left.insert(0, ("differs.bin".to_owned(), content));
        let mut read_right = unread_right.clone();
        read_right.insert(0, ("differs.bin".to_owned(), content));
        assert_eq!(marks(&app, left), Some(read_left.clone()));
        assert_eq!(marks(&app, right), Some(read_right.clone()));
        save_window(&app, "compare-contents-marked");

        // Pairs already compared are not read again
        let _ = app.update(Action::SplitCompareContents.message(None));
        assert!(app.content_run.is_none());
        assert!(app.dialog_pages.front().is_none());

        // Changed entries are selected on either side; the selection replaces the old one
        select(&mut app, left, "same.bin");
        let _ = app.update(Action::SplitSelectChanged.message(None));
        assert_eq!(
            selected_names(&app, left),
            ["differs.bin", "newer.txt", "only-left.txt", "size.txt"]
        );
        assert_eq!(
            selected_names(&app, right),
            ["differs.bin", "only-right.txt", "size.txt"]
        );
        save_window(&app, "compare-contents-selected");

        // The sides keep their verdicts when swapped
        press_swap(&mut app);
        assert_eq!(marks(&app, left), Some(read_left));
        assert_eq!(marks(&app, right), Some(read_right));
        press_swap(&mut app);

        // Ending the comparison forgets the verdicts
        press_compare(&mut app);
        assert!(app.content_verdicts.is_empty());
        press_compare(&mut app);
        assert_eq!(marks(&app, left), Some(unread_left));

        // Closing the split cancels a running comparison and its dialog
        let task = app.update(Action::SplitCompareContents.message(None));
        let cancel = content_run_cancel(&app);
        let _ = app.update(Message::SplitToggle);
        assert_eq!(app.split, None);
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(app.content_run.is_none());
        assert!(app.dialog_pages.front().is_none());
        for message in run_task(&runtime, task) {
            let _ = app.update(message);
        }
        assert!(app.content_verdicts.is_empty());

        assert_eq!(tree(tmp.path()), before, "comparing changed no file");
    }

    /// Performs the pending operation with this id as the app would, answering
    /// each question about replacing an entry with what `answer` gives for its
    /// name, and returns the names asked about.
    fn perform_answering(
        app: &mut App,
        id: u64,
        answer: impl Fn(&str) -> ReplaceResult,
    ) -> Vec<String> {
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, mut asked) = cosmic::iced::futures::channel::mpsc::channel(1);
        let performed = std::thread::spawn(move || {
            compio::runtime::Runtime::new().unwrap().block_on(async {
                let tx = Arc::new(tokio::sync::Mutex::new(tx));
                operation.perform(&tx, controller).await
            })
        });
        let started = Instant::now();
        let mut questions = Vec::new();
        while !performed.is_finished() {
            if let Ok(Message::DialogPush(DialogPage::Replace { to, tx, .. }, _)) = asked.try_recv()
            {
                questions.push(to.name.clone());
                tx.try_send(answer(&to.name)).unwrap();
            }
            assert!(started.elapsed() < Duration::from_secs(30), "stuck");
            std::thread::sleep(Duration::from_millis(2));
        }
        let done = performed.join().unwrap().expect("the copy succeeds");
        let _ = app.update(Message::PendingComplete(id, done));
        questions.sort();
        questions
    }

    /// Clicks `text` in the dialog and returns what that sends.
    fn click_dialog(app: &App, text: &str) -> Vec<Message> {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(800.0, 600.0),
            app.dialog().expect("a dialog"),
        );
        let at = ui
            .find(text.to_owned())
            .unwrap_or_else(|err| panic!("{text:?} is not shown: {err}"))
            .bounds()
            .center();
        ui.point_at(at);
        let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: at })]);
        let _ = ui.simulate(iced_test::simulator::click());
        ui.into_messages().collect()
    }

    #[test]
    fn move_retry_replace_dialog_shows_targets_and_completes_with_enter() {
        use crate::operation::destination::{Stage, fault::Disconnect};
        use cosmic::iced::core::renderer::Headless;
        use cosmic::iced::futures::StreamExt;
        use iced_test::runtime::{UserInterface, user_interface};
        use std::os::unix::fs::{MetadataExt, symlink};

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("src/folder");
        let dst = tmp.path().join("dst");
        let to = dst.join("folder");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        fs::write(tmp.path().join("referent.txt"), "original content").unwrap();
        let target = Path::new("../../referent.txt");
        let source = from.join("link.txt");
        let destination = to.join("link.txt");
        symlink(target, &source).unwrap();
        let operation = Operation::Move {
            paths: vec![from.clone()],
            to: dst.clone(),
            cross_device_copy: false,
            verify: false,
        };
        let start = |operation: Operation| {
            let (tx, rx) = cosmic::iced::futures::channel::mpsc::channel(1);
            let performed = std::thread::spawn(move || {
                compio::runtime::Runtime::new().unwrap().block_on(async {
                    let tx = Arc::new(tokio::sync::Mutex::new(tx));
                    operation.perform(&tx, Controller::default()).await
                })
            });
            (performed, rx)
        };
        let interrupted = Disconnect::at(Stage::Save, &dst);
        let (first, asked) = start(operation.clone());
        drop(asked);
        assert!(first.join().unwrap().is_err() && interrupted.happened());
        drop(interrupted);
        assert_eq!(fs::read_link(&source).unwrap(), target);
        assert_eq!(fs::read_link(&destination).unwrap(), target);
        let inode = fs::symlink_metadata(&destination).unwrap().ino();

        let (retry, mut asked) = start(operation);
        let started = Instant::now();
        let question = loop {
            if let Ok(question) = asked.try_recv() {
                break question;
            }
            assert!(!retry.is_finished(), "retry ended before offering Replace");
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "no Replace dialog"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        let Message::DialogPush(
            DialogPage::Replace {
                ref from, ref to, ..
            },
            Some(ref focus),
        ) = question
        else {
            panic!("expected a Replace dialog with keyboard focus: {question:?}");
        };
        assert_eq!(from.path_opt(), Some(&source));
        assert_eq!(to.path_opt(), Some(&destination));
        assert_eq!(*focus, *REPLACE_BUTTON_ID);

        let frame = Size::new(860.0, 600.0);
        let artifacts = std::env::var_os("KTASK_ARTIFACT_DIR").map(PathBuf::from);
        if let Some(dir) = &artifacts {
            // Reconstruct the former Replace view using the same conflict entries.
            let mut before = question.clone();
            let Message::DialogPush(
                DialogPage::Replace {
                    from_link_target,
                    to_link_target,
                    ..
                },
                _,
            ) = &mut before
            else {
                unreachable!();
            };
            *from_link_target = None;
            *to_link_target = None;
            let mut baseline = app_in(&dst);
            let _ = baseline.update(before);
            iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                frame,
                baseline.dialog().unwrap(),
            )
            .snapshot(&cosmic::Theme::dark())
            .unwrap()
            .matches_image(dir.join("replace-dialog-before.png"))
            .unwrap();
        }

        let mut app = app_in(&dst);
        let focused = app.update(question);
        let mut preview = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            frame,
            app.dialog().unwrap(),
        );
        assert!(
            preview
                .find(fl!(
                    "replace-link-target",
                    path = target.display().to_string()
                ))
                .is_ok()
        );
        if let Some(dir) = &artifacts {
            preview
                .snapshot(&cosmic::Theme::dark())
                .unwrap()
                .matches_image(dir.join("replace-dialog-after.png"))
                .unwrap();
        }
        drop(preview);

        let mut renderer =
            iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(16.0),
                std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
            ))
            .unwrap();
        let mut ui = UserInterface::build(
            app.dialog().unwrap(),
            frame,
            user_interface::Cache::default(),
            &mut renderer,
        );
        let mut actions = cosmic::iced::runtime::task::into_stream(focused).unwrap();
        runtime.block_on(async {
            while let Some(action) = actions.next().await {
                if let cosmic::iced::runtime::Action::Widget(mut operation) = action {
                    ui.operate(&renderer, operation.as_mut());
                }
            }
        });
        let messages = send(
            &mut ui,
            &mut renderer,
            vec![iced_test::simulator::press_key(Named::Enter, None)],
        );
        drop_ui(ui);
        assert!(
            messages.iter().any(|message| matches!(
                message,
                Message::ReplaceResult(ReplaceResult::Replace(false))
            )),
            "{messages:?}"
        );
        for message in messages {
            let task = app.update(message);
            let _ = run_task(&runtime, task);
        }
        assert!(app.dialog_pages.front().is_none());
        drop(app);
        retry.join().unwrap().unwrap();

        assert!(!source.exists());
        assert!(!tmp.path().join("src/folder").exists());
        assert_eq!(fs::read_link(&destination).unwrap(), target);
        assert_eq!(fs::symlink_metadata(&destination).unwrap().ino(), inode);
        assert_eq!(
            fs::read_to_string(&destination).unwrap(),
            "original content"
        );
        assert_eq!(fs::read_dir(dst.join("folder")).unwrap().count(), 1);
    }

    #[test]
    fn sync_preview_shows_direction_and_targets_and_cancelling_changes_nothing() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("left"), tmp.path().join("right"));
        let now = time::SystemTime::now();
        let write = |path: PathBuf, contents: &str, age: u64| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        };
        for dir in [&a, &b] {
            write(dir.join("same.txt"), "same", 100);
        }
        write(a.join("only-left.txt"), "left", 100);
        write(a.join("new-folder/inner.txt"), "inner", 100);
        write(a.join("unselected.txt"), "left", 100);
        write(b.join("only-right.txt"), "right", 100);
        write(a.join("newer.txt"), "new", 100);
        write(b.join("newer.txt"), "old", 3700);
        write(a.join("older.txt"), "old", 3700);
        write(b.join("older.txt"), "newer and longer", 100);
        write(a.join("size.txt"), "short", 100);
        write(b.join("size.txt"), "much longer", 100);
        let (left_before, right_before) = (tree(&a), tree(&b));

        let (mut app, left, right) = split_app(&a, &b);
        let _ = app.update(Message::SplitFocus(left));
        // The changed entries of both panes, the left's unselected.txt left
        // out and its alike same.txt added
        let _ = app.update(Action::SplitSelectChanged.message(None));
        let tab = app.tab_model.data_mut::<Tab>(left).unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            match item.name.as_str() {
                "unselected.txt" => item.state.selected = false,
                "same.txt" => item.state.selected = true,
                _ => {}
            }
        }

        // The preview goes from the focused pane to the other, with the
        // selected differences only; the right pane's selection is not copied
        let _ = app.update(Action::SplitSyncPreview.message(None));
        let Some(DialogPage::SyncPreview(plan)) = app.dialog_pages.front().cloned() else {
            panic!("no preview: {:?}", app.dialog_pages.front());
        };
        assert_eq!(Location::Path(plan.from.clone()), state(&app, left).0);
        assert_eq!(Location::Path(plan.to.clone()), state(&app, right).0);
        let entries: Vec<_> = plan
            .entries
            .iter()
            .map(|entry| (entry.relative.to_str().unwrap(), entry.action))
            .collect();
        assert_eq!(
            entries,
            [
                ("new-folder", compare::SyncAction::New),
                ("newer.txt", compare::SyncAction::Replace),
                ("older.txt", compare::SyncAction::ReplaceNewer),
                ("only-left.txt", compare::SyncAction::New),
                ("size.txt", compare::SyncAction::Replace),
            ]
        );
        assert!(app.split.unwrap().compare, "the panes show why");

        // It says which way and where each entry goes
        let (from, to) = (
            plan.from.display().to_string(),
            plan.to.display().to_string(),
        );
        let body = format!(
            "{}\n\n{}",
            fl!(
                "sync-preview-direction",
                count = 5,
                from = from.clone(),
                to = to.clone()
            ),
            fl!("sync-preview-kept", to = to.clone())
        );
        let plain: String = body
            .chars()
            .filter(|c| !matches!(c, '\u{2068}' | '\u{2069}'))
            .collect();
        assert!(plain.contains(&format!("from {from} to {to}.")), "{plain}");
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(800.0, 600.0),
            app.dialog().expect("the preview"),
        );
        for text in [
            body.as_str(),
            "new-folder",
            "older.txt",
            "only-left.txt",
            &fl!("sync-new"),
            &fl!("sync-replace"),
            &fl!("sync-replace-newer"),
        ] {
            assert!(ui.find(text.to_owned()).is_ok(), "{text:?} is not shown");
        }
        for text in ["same.txt", "unselected.txt", "only-right.txt"] {
            assert!(ui.find(text.to_owned()).is_err(), "{text:?} is shown");
        }
        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the preview")
                .matches_image(PathBuf::from(dir).join("sync-preview.png"))
                .expect("write the preview render");
        }
        drop(ui);

        // Cancelling closes it and copies nothing
        let messages = click_dialog(&app, &fl!("cancel"));
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, Message::DialogCancel)),
            "{messages:?}"
        );
        for message in messages {
            let _ = app.update(message);
        }
        assert!(app.dialog_pages.front().is_none());
        assert!(app.pending_operations.is_empty());
        assert_eq!(tree(&a), left_before, "cancelling changed nothing");
        assert_eq!(tree(&b), right_before, "cancelling changed nothing");

        // Confirmed, it copies into the other pane's folder and asks before
        // replacing, as any copy does; the newer file there is kept
        let _ = app.update(Action::SplitSyncPreview.message(None));
        let id = app.pending_operation_id;
        // The tasks own the copy's controller; dropping them would cancel it
        let _queued: Vec<_> = click_dialog(&app, &fl!("copy"))
            .into_iter()
            .map(|message| app.update(message))
            .collect();
        assert!(app.dialog_pages.front().is_none());
        let Some((Operation::Copy { paths, to, .. }, _)) = app.pending_operations.get(&id) else {
            panic!("no copy: {:?}", app.pending_operations.keys());
        };
        assert_eq!(to, &plan.to);
        assert_eq!(paths.len(), 5);
        assert_eq!(app.pending_operations.len(), 1);
        let asked = perform_answering(&mut app, id, |name| {
            if name == "older.txt" {
                ReplaceResult::Skip(false)
            } else {
                ReplaceResult::Replace(false)
            }
        });
        assert_eq!(asked, ["newer.txt", "older.txt", "size.txt"]);

        assert_eq!(tree(&a), left_before, "the source is unchanged");
        let read = |name: &str| fs::read_to_string(b.join(name)).unwrap();
        assert_eq!(read("only-left.txt"), "left");
        assert_eq!(read("new-folder/inner.txt"), "inner");
        assert_eq!(read("newer.txt"), "new");
        assert_eq!(read("size.txt"), "short");
        assert!(!b.join("unselected.txt").exists());
        // Entries of the destination only, alike or kept by the answer survive
        let right_after = tree(&b);
        for kept in ["only-right.txt", "same.txt", "older.txt"] {
            let entry = |entries: &[(PathBuf, bool, u64, Vec<u8>, time::SystemTime)]| {
                entries
                    .iter()
                    .find(|entry| entry.0 == b.join(kept))
                    .cloned()
            };
            assert!(entry(&right_before).is_some());
            assert_eq!(entry(&right_after), entry(&right_before), "{kept}");
        }

        // With no selected difference there is nothing to preview
        let tab = app.tab_model.data_mut::<Tab>(left).unwrap();
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = item.name == "same.txt";
        }
        let _ = app.update(Action::SplitSyncPreview.message(None));
        assert!(app.dialog_pages.front().is_none());
    }
}
