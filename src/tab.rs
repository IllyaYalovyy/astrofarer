#[cfg(feature = "desktop")]
use cosmic::desktop::fde::{DesktopEntry, get_languages_from_env};
use cosmic::iced::advanced::graphics;
use cosmic::iced::advanced::text::{self, Paragraph};
use cosmic::iced::alignment::Vertical;
use cosmic::iced::clipboard::dnd::DndAction;
use cosmic::iced::clipboard::mime::AllowedMimeTypes;
use cosmic::iced::core::mouse::ScrollDelta;
use cosmic::iced::core::widget::tree;
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::Modifiers;
use cosmic::iced::widget::scrollable::{self, AbsoluteOffset, Viewport};
use cosmic::iced::widget::{rule, stack};
use cosmic::iced::{
    Alignment, Border, Color, ContentFit, Length, Point, Rectangle, Size, Subscription, Vector,
    padding, stream, window,
};
use cosmic::widget::menu::action::MenuAction;
use cosmic::widget::menu::key_bind::KeyBind;
use cosmic::widget::{self, DndDestination, DndSource, Id, RcElementWrapper, Widget, space};
use cosmic::{Apply, Element, cosmic_theme, font, theme};
use i18n_embed::LanguageLoader;
use icu::datetime::{DateTimeFormatter, fieldsets};
use mime_guess::{Mime, mime};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::hash::Hash;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, RwLock, atomic};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Notify, mpsc};

use crate::app::{Action, PreviewItem, PreviewKind};
use crate::clipboard::{ClipboardCopy, ClipboardKind, ClipboardPaste};
use crate::columns::{
    CONDENSED_WIDTH, ColumnConfig, EXACT_SIZE_WIDTH, ListColumns, MIN_COLUMN_WIDTH,
    OPTIONAL_COLUMNS, ResizableHeader,
};
use crate::compare::{self, Difference};
use crate::config::{
    ContextActionPreset, ICON_SCALE_MAX, ICON_SIZE_GRID, IconSizes, TabConfig, ThumbCfg,
};
use crate::dialog::DialogKind;
use crate::edge_scroll::EdgeScroll;
use crate::folder_size::{FolderSize, FolderSizes, SizeCell, SizeKey, compare_sizes};
use crate::format_time::{FormatTime, date_time_formatter, format_time, time_formatter};
use crate::git_status::{GitBadge, GitBadges};
use crate::grouping::{GroupBy, GroupKey};
use crate::icon_badge::with_badges;
use crate::item::{
    ChecksumState, DirProgress, DirSize, FileChecksums, Item, ItemMetadata, ItemThumbnail, Owner,
    SearchItem, folder_name, item_from_path, item_from_search_item, permissions_label,
};
use crate::large_image::{
    LargeImageManager, decode_large_image, should_use_dedicated_worker, should_use_tiling,
};
use crate::localize::LANGUAGE_SORTER;
use crate::location::{EditLocation, Location, SearchLocation};
use crate::scan::{SearchOutcome, SearchProgress, SearchQuery, scan_search};
use crate::templates::Templates;
use crate::trash::TrashItemSize;
use crate::{FxOrderMap, fl, format_size, menu, mime_app, mouse_area, size_label};

mod dir_sizes;
mod list_groups;
mod status_bar;

pub(crate) use self::status_bar::available_space;
use list_groups::{GROUP_HEADER_HEIGHT, ListEntry, ListMetrics, Motion};

pub const DOUBLE_CLICK_DURATION: Duration = Duration::from_millis(500);
pub const HOVER_DURATION: Duration = Duration::from_millis(1600);
pub const TYPE_SELECT_TIMEOUT: Duration = Duration::from_millis(1000);
const MAX_SEARCH_LATENCY: Duration = Duration::from_millis(20);
const MAX_SEARCH_RESULTS: usize = 200;
pub const THUMBNAIL_SIZE: u32 = (ICON_SIZE_GRID as u32) * (ICON_SCALE_MAX as u32);

/// Limits how many thumbnails are made at once.
pub static THUMB_SEMAPHORE: LazyLock<tokio::sync::Semaphore> = LazyLock::new(|| {
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    tokio::sync::Semaphore::const_new(workers.min(4))
});

pub(crate) static SORT_OPTION_FALLBACK: LazyLock<FxHashMap<String, (HeadingOptions, bool)>> =
    LazyLock::new(|| {
        FxHashMap::from_iter(dirs::download_dir().into_iter().map(|dir| {
            (
                Location::Path(dir).normalize().to_string(),
                (HeadingOptions::Modified, false),
            )
        }))
    });

/// The state an item's button is drawn in.
#[derive(Clone, Copy)]
struct ItemLook {
    selected: bool,
    highlighted: bool,
    cut: bool,
    accent: bool,
    condensed_radius: bool,
    desktop: bool,
}

fn button_appearance(theme: &theme::Theme, look: ItemLook, focused: bool) -> widget::button::Style {
    let ItemLook {
        selected,
        highlighted,
        cut,
        accent,
        condensed_radius,
        desktop,
    } = look;
    let cosmic = theme.cosmic();
    let mut appearance = widget::button::Style::new();
    if selected {
        if accent {
            appearance.background = Some(Color::from(cosmic.accent_color()).into());
            appearance.icon_color = Some(Color::from(cosmic.on_accent_color()));
            if cut {
                appearance.text_color = Some(Color::from(cosmic.accent.on_disabled));
            } else {
                appearance.text_color = Some(Color::from(cosmic.on_accent_color()));
            }
        } else {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
        }
    } else if highlighted {
        if accent {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
            appearance.icon_color = Some(Color::from(cosmic.on_bg_component_color()));
            appearance.text_color = Some(Color::from(cosmic.on_bg_component_color()));
            if cut {
                appearance.text_color = Some(Color::from(
                    cosmic.background(theme.transparent).component.on_disabled,
                ));
            } else {
                appearance.text_color = Some(Color::from(cosmic.on_bg_component_color()));
            }
        } else {
            appearance.background = Some(Color::from(cosmic.bg_component_color()).into());
        }
    } else if desktop {
        appearance.background = Some(Color::from(cosmic.bg_color()).into());
        appearance.icon_color = Some(Color::from(cosmic.on_bg_color()));
        if cut {
            appearance.text_color = Some(Color::from(
                cosmic.background(theme.transparent).component.disabled,
            ));
        } else {
            appearance.text_color = Some(Color::from(cosmic.on_bg_color()));
        }
    } else if cut {
        appearance.text_color = Some(Color::from(
            cosmic.background(theme.transparent).component.on_disabled,
        ));
    }
    if focused && accent {
        appearance.outline_width = 1.0;
        appearance.outline_color = Color::from(cosmic.accent_color());
        appearance.border_width = 2.0;
        appearance.border_color = Color::TRANSPARENT;
    }
    if condensed_radius {
        appearance.border_radius = cosmic.radius_xs().into();
    } else {
        appearance.border_radius = cosmic.radius_s().into();
    }
    appearance
}

fn button_style(
    selected: bool,
    highlighted: bool,
    cut: bool,
    accent: bool,
    condensed_radius: bool,
    desktop: bool,
) -> theme::Button {
    let look = ItemLook {
        selected,
        highlighted,
        cut,
        accent,
        condensed_radius,
        desktop,
    };
    theme::Button::Custom {
        active: Box::new(move |focused, theme| button_appearance(theme, look, focused)),
        disabled: Box::new(move |theme| button_appearance(theme, look, false)),
        hovered: Box::new(move |focused, theme| button_appearance(theme, look, focused)),
        pressed: Box::new(move |focused, theme| button_appearance(theme, look, focused)),
    }
}

/// Text of an item marked as different from the other pane of a split view:
/// bold, and in the color of `style` unless the item is selected, whose
/// highlight sets the color of its text.
fn mark_difference<'a>(
    text: widget::Text<'a, cosmic::Theme, cosmic::Renderer>,
    differs: bool,
    selected: bool,
    style: fn(&cosmic::Theme) -> cosmic::iced::widget::text::Style,
) -> widget::Text<'a, cosmic::Theme, cosmic::Renderer> {
    if !differs {
        return text;
    }
    let text = text.font(cosmic::font::bold());
    if selected {
        text
    } else {
        text.class(theme::Text::Custom(style))
    }
}

pub static MODE_NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
    vec![
        // Mode 0
        fl!("none"),
        // Mode 1
        fl!("execute-only"),
        // Mode 2
        fl!("write-only"),
        // Mode 3
        fl!("write-execute"),
        // Mode 4
        fl!("read-only"),
        // Mode 5
        fl!("read-execute"),
        // Mode 6
        fl!("read-write"),
        // Mode 7
        fl!("read-write-execute"),
    ]
});

pub const MODE_SHIFT_USER: u32 = 6;
pub const MODE_SHIFT_GROUP: u32 = 3;
pub const MODE_SHIFT_OTHER: u32 = 0;

pub const fn get_mode_part(mode: u32, shift: u32) -> u32 {
    (mode >> shift) & 0o7
}

pub fn set_mode_part(mode: u32, shift: u32, bits: u32) -> u32 {
    assert!(bits <= 0o7);
    (mode & !(0o7 << shift)) | (bits << shift)
}

//TODO: replace with Path::has_trailing_sep when stable
fn has_trailing_sep(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .last()
        .copied()
        .is_some_and(|b| path::is_separator(b as char))
}

fn tab_complete(path: &Path) -> Result<Vec<(String, PathBuf)>, Box<dyn Error>> {
    let parent = if has_trailing_sep(path) && path.is_dir() {
        // Show completions inside existing child directory instead of parent
        path
    } else {
        path.parent()
            .ok_or_else(|| format!("path has no parent {}", path.display()))?
    };

    let child_os = path.strip_prefix(parent)?;
    let child = child_os
        .to_str()
        .ok_or_else(|| format!("invalid UTF-8 {}", child_os.display()))?;

    let pattern = format!("^{}", regex::escape(child));
    let regex = regex::RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()?;

    let mut completions = Vec::new();
    for entry_res in fs::read_dir(parent)? {
        let entry = entry_res?;
        let file_name_os = entry.file_name();
        let Some(file_name) = file_name_os.to_str() else {
            continue;
        };
        // Don't list hidden files before entering a pattern
        if pattern == "^" && file_name.starts_with('.') {
            continue;
        }
        if regex.is_match(file_name) {
            completions.push((file_name.to_string(), entry.path()));
        }
    }

    completions.sort_by(|a, b| LANGUAGE_SORTER.compare(&a.0, &b.0));
    completions.truncate(8);
    Ok(completions)
}

#[cfg(feature = "desktop")]
pub fn parse_desktop_file(path: &Path) -> (Option<String>, Option<String>) {
    let locales = get_languages_from_env();
    let entry = match DesktopEntry::from_path(path, Some(&locales)) {
        Ok(ok) => ok,
        Err(err) => {
            log::warn!("failed to parse {}: {}", path.display(), err);
            return (None, None);
        }
    };
    (
        entry.name(&locales).map(|s| s.into_owned()),
        entry.icon().map(str::to_string),
    )
}

/// Folders before files when `folders_first`, whichever way the column is sorted.
fn compare_folders(a: &Item, b: &Item, folders_first: bool) -> Ordering {
    if folders_first {
        b.metadata.is_dir().cmp(&a.metadata.is_dir())
    } else {
        Ordering::Equal
    }
}

/// Orders the values of a column by `compare`. Unknown ones go last in both directions.
fn compare_known<T>(
    a: Option<T>,
    b: Option<T>,
    ascending: bool,
    compare: impl Fn(&T, &T) -> Ordering,
) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if ascending => compare(&a, &b),
        (Some(a), Some(b)) => compare(&b, &a),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// Name of a user of this system. This may wait for a directory service on the network.
fn user_name(uid: u32) -> Option<String> {
    uzers::get_user_by_uid(uid).and_then(|user| user.name().to_str().map(str::to_owned))
}

pub struct TaskWrapper(pub cosmic::Task<Message>);

impl From<cosmic::Task<Message>> for TaskWrapper {
    fn from(task: cosmic::Task<Message>) -> Self {
        Self(task)
    }
}

impl fmt::Debug for TaskWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskWrapper").finish()
    }
}

#[derive(Debug)]
pub enum Command {
    Action(Action),
    Surface(cosmic::surface::Action<Message>),
    AddNetworkDrive,
    AddToSidebar(PathBuf),
    AutoScroll(Option<f32>),
    ChangeLocation(String, Location, Option<Vec<PathBuf>>),
    Delete(Vec<PathBuf>),
    DropFiles(PathBuf, ClipboardPaste),
    ClearRecents,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(cosmic::desktop::DesktopEntryData, usize),
    Iced(TaskWrapper),
    OpenFile(Vec<PathBuf>),
    OpenInNewTab(PathBuf),
    OpenInNewWindow(PathBuf),
    OpenTrash,
    Preview(PreviewKind),
    RunContextAction(usize),
    SetOpenWith(Mime, String),
    SetPermissions(PathBuf, u32),
    SetMultiplePermissions(Vec<(PathBuf, u32)>),
    SetGroupBy(String, GroupBy),
    SetSort(String, HeadingOptions, bool),
    SetColumns(ColumnConfig),
    WindowDrag,
    WindowToggleMaximize,
}

#[derive(Clone, Debug)]
pub enum Message {
    AddNetworkDrive,
    AutoScroll(Option<f32>),
    Click(Option<usize>),
    DoubleClick(Option<usize>),
    ClickRelease(Option<usize>),
    Config(TabConfig),
    ContextAction(Action),
    RightClickBackground,
    Surface(cosmic::surface::Action<Message>),
    LocationContextMenuIndex(Option<usize>),
    LocationMenuAction(LocationMenuAction),
    Drag(Option<Rectangle>),
    DragEnd,
    EditLocation(Option<EditLocation>),
    EditLocationComplete(usize),
    EditLocationEnable,
    EditLocationSubmit,
    EditLocationTab,
    OpenInNewTab(PathBuf),
    ClearRecents,
    EmptyTrash,
    #[cfg(feature = "desktop")]
    ExecEntryAction(Option<PathBuf>, usize),
    Gallery(bool),
    GalleryPrevious,
    GalleryNext,
    GalleryToggle,
    GoNext,
    GoPrevious,
    ItemDown,
    ItemLeft,
    ItemPageDown,
    ItemPageUp,
    ItemRight,
    ItemUp,
    Location(Location),
    LocationUp,
    Open(Option<PathBuf>),
    Reload,
    RightClick(Option<Point>, Option<usize>),
    MiddleClick(usize),
    Resize(Rectangle),
    Scroll(Viewport),
    ScrollTab(f32),
    ScrollToFocused,
    SearchContext(Location, SearchContextWrapper),
    SearchReady(bool),
    SearchOutcome(Location, SearchOutcome),
    /// Stops the running search and keeps what it found.
    SearchStop,
    SelectAll,
    SelectFirst,
    SelectLast,
    SetOpenWith(Mime, String),
    RunContextAction(usize),
    SetPermissions(PathBuf, u32),
    ShiftPermissions(Option<(PathBuf, u32)>, u32, u32),
    SetGroupBy(GroupBy),
    SetSort(HeadingOptions, bool),
    TabComplete(PathBuf, Vec<(String, PathBuf)>),
    Thumbnail(PathBuf, ItemThumbnail),
    ToggleSort(HeadingOptions),
    /// A section header of the grouped list view was clicked
    ToggleGroup(GroupKey),
    /// A column divider is being dragged to this width
    ResizeColumn(HeadingOptions, f32),
    ResizeColumnEnd,
    ResetColumn(HeadingOptions),
    Drop(Option<(Location, ClipboardPaste)>),
    DndHover(Location),
    DndEnter(Location),
    DndLeave(Location),
    WindowDrag,
    WindowToggleMaximize,
    ZoomIn,
    ZoomOut,
    HighlightDeactivate(usize),
    HighlightActivate(usize),
    /// Count the contents of these folders, as asked in Details
    CalculateDirSizes(Vec<PathBuf>),
    /// Outcome of the Details walk with this identifier
    DirectorySize(u64, DirSize),
    DirectorySizeProgress(u64, DirProgress),
    /// Counts the sizes of the selected folders of the list view
    CalculateSelectedFolderSizes,
    /// Counts the sizes of all folders of the list view
    CalculateAllFolderSizes,
    /// Stops counting folder sizes for the list, keeping those already counted.
    StopFolderSizes,
    /// Running total of a folder size walk of the list view
    FolderSizeProgress(u64, DirProgress),
    FolderSizeCounted(u64, FolderSize),
    /// The name of a user of this system, if there is one.
    UserName(u32, Option<String>),
    #[cfg(feature = "gvfs")]
    DirectoryChildren(PathBuf, usize),
    Checksums(PathBuf, ChecksumState),
    CalculateChecksums(PathBuf),
    CopyChecksum(String),
    ImageDecoded(PathBuf, u32, u32, Vec<u8>, Option<(u32, u32)>, u64), // path, width, height, pixels, display_size, generation
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LocationMenuAction {
    OpenInNewTab(usize),
    OpenInNewWindow(usize),
    Preview(usize),
    AddToSidebar(usize),
}

impl MenuAction for LocationMenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        Message::LocationMenuAction(*self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub enum View {
    Grid,
    List,
}
#[derive(Clone, Copy, Debug, Hash, PartialEq, PartialOrd, Ord, Eq, Deserialize, Serialize)]
pub enum HeadingOptions {
    Name = 0,
    Modified,
    Size,
    TrashedOn,
    Type,
    Created,
    Owner,
    Permissions,
    Extension,
}

impl fmt::Display for HeadingOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => write!(f, "{}", fl!("name")),
            Self::Modified => write!(f, "{}", fl!("modified")),
            Self::Size => write!(f, "{}", fl!("size")),
            Self::TrashedOn => write!(f, "{}", fl!("trashed-on")),
            Self::Type => write!(f, "{}", fl!("column-type")),
            Self::Created => write!(f, "{}", fl!("column-created")),
            Self::Owner => write!(f, "{}", fl!("owner")),
            Self::Permissions => write!(f, "{}", fl!("column-permissions")),
            Self::Extension => write!(f, "{}", fl!("column-extension")),
        }
    }
}

impl HeadingOptions {
    pub fn names() -> Vec<String> {
        vec![
            Self::Name.to_string(),
            Self::Modified.to_string(),
            Self::Size.to_string(),
            Self::TrashedOn.to_string(),
            Self::Type.to_string(),
            Self::Created.to_string(),
            Self::Owner.to_string(),
            Self::Permissions.to_string(),
            Self::Extension.to_string(),
        ]
    }
}

#[derive(Clone, Debug)]
pub enum Mode {
    App,
    Desktop,
    Dialog(DialogKind),
}

impl Mode {
    /// Whether multiple files can be selected in this mode
    pub fn multiple(&self) -> bool {
        match self {
            Self::App | Self::Desktop => true,
            Self::Dialog(dialog) => dialog.multiple(),
        }
    }
}

/// Coalesces result notifications until the tab processes the next batch.
#[derive(Default)]
struct SearchWake {
    pending: atomic::AtomicBool,
    notify: Notify,
}

impl SearchWake {
    /// Requests an update, unless one is already outstanding.
    fn signal(&self) {
        if !self.pending.swap(true, atomic::Ordering::SeqCst) {
            self.notify.notify_one();
        }
    }

    /// Acknowledges the outstanding update before draining results.
    fn take(&self) -> bool {
        self.pending.swap(false, atomic::Ordering::SeqCst)
    }
}

struct SearchContext {
    results_rx: mpsc::Receiver<SearchItem>,
    /// Wakes the search subscription when results are available to display.
    ready: Arc<SearchWake>,
    last_modified_opt: Arc<RwLock<Option<SystemTime>>>,
    progress: Arc<SearchProgress>,
    /// The search reads file contents.
    reads_contents: bool,
}

/// A running search that reads file contents, as the operations panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchActivity {
    /// Where it searches.
    pub scope: SearchLocation,
    /// The search text as typed.
    pub term: String,
    /// Files and folders looked at.
    pub checked: u64,
    /// Files whose contents were checked.
    pub read: u64,
    /// Results found so far.
    pub found: usize,
}

pub struct SearchContextWrapper(Option<SearchContext>);

impl Clone for SearchContextWrapper {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl fmt::Debug for SearchContextWrapper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchContextWrapper").finish()
    }
}

pub struct Tab {
    pub location: Location,
    pub location_ancestors: Vec<(Location, String)>,
    pub location_title: String,
    /// Breadcrumb whose context menu is open, drawn as active while it shows
    pub location_context_menu_index: Option<usize>,
    pub mode: Mode,
    pub scroll_opt: Option<AbsoluteOffset>,
    pub size_opt: Cell<Option<Size>>,
    pub content_height_opt: Cell<Option<f32>>,
    pub viewport_opt: Option<Rectangle>,
    pub item_view_size_opt: Cell<Option<Size>>,
    pub edit_location: Option<EditLocation>,
    pub edit_location_id: widget::Id,
    pub history_i: usize,
    pub history: Vec<Location>,
    pub config: TabConfig,
    pub thumb_config: ThumbCfg,
    pub sort_name: HeadingOptions,
    pub sort_direction: bool,
    /// The folder's own list view grouping; `None` follows the global default
    pub group_by_opt: Option<GroupBy>,
    collapsed_groups: FxHashSet<GroupKey>,
    /// Section header that has the keyboard focus
    focused_group: Option<GroupKey>,
    /// Where the section headers were last placed
    group_headers: RefCell<Vec<(GroupKey, Rectangle)>>,
    pub gallery: bool,
    pub(crate) parent_item_opt: Option<Box<Item>>,
    pub(crate) items_opt: Option<Vec<Item>>,
    pub dnd_hovered: Option<(Location, Instant)>,
    pub(crate) scrollable_id: widget::Id,
    /// Shown in the pane of a split view without the focus: its selection is
    /// drawn without the accent color, so only the focused pane's stands out
    pub(crate) unfocused_pane: bool,
    select_focus: Option<usize>,
    select_range: Option<(usize, usize)>,
    clicked: Option<usize>,
    selected_clicked: bool,
    last_right_click: Option<usize>,
    search_context: Option<SearchContext>,
    /// What the finished search of this location could not do.
    search_outcome: SearchOutcome,
    /// The search of this location was stopped before it finished, so its
    /// results are partial.
    search_stopped: bool,
    date_time_formatter: DateTimeFormatter<fieldsets::YMDT>,
    time_formatter: DateTimeFormatter<fieldsets::T>,
    window_id: Option<window::Id>,
    large_image_manager: LargeImageManager,
    /// Total folder sizes of the list view; interior mutability lets drawing read the
    /// mounts and building the subscriptions start walks.
    pub(crate) folder_sizes: RefCell<FolderSizes>,
    /// Names of the owners looked up for the Owner column; `None` for users without one
    user_names: FxHashMap<u32, Option<String>>,
    /// Last answer about available space, with the folder it was asked for
    available_space: Option<(PathBuf, u64)>,
    /// Folders the user asked Details to count
    dir_sizes: FxHashMap<PathBuf, dir_sizes::DirCount>,
    dir_size_listing: Option<Arc<dir_sizes::Listing>>,
    /// Git badges as last read for the folder, shared by the tabs read together
    git_badges: Arc<GitBadges>,
}

/// Calculate file checksums in a single pass over the file. To add another
/// digest, hash it alongside `sha256_hasher` in the loop below and add a field
/// to [`FileChecksums`]; the file is only read once.
async fn calculate_checksums(path: &Path) -> Result<FileChecksums, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut file = File::open(&path).map_err(|e| e.to_string())?;
        let mut sha256_hasher = Sha256::new();

        let mut buffer = [0u8; 8192];
        loop {
            let bytes_read = file.read(&mut buffer).map_err(|e| e.to_string())?;
            if bytes_read == 0 {
                break;
            }
            sha256_hasher.update(&buffer[..bytes_read]);
        }

        Ok(FileChecksums {
            sha256: sha256_hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

impl Tab {
    pub fn new(
        location: Location,
        config: TabConfig,
        thumb_config: ThumbCfg,
        sorting_options: Option<&FxOrderMap<String, (HeadingOptions, bool)>>,
        scrollable_id: widget::Id,
        window_id: Option<window::Id>,
    ) -> Self {
        let location_str = location.to_string();
        let (sort_name, sort_direction) = sorting_options
            .and_then(|opts| opts.get(&location_str))
            .or_else(|| SORT_OPTION_FALLBACK.get(&location_str))
            .copied()
            .unwrap_or((HeadingOptions::Name, true));
        let location = location.normalize();
        let location_ancestors = location.ancestors();
        let location_title = location.title();
        let history = vec![location.clone()];
        Self {
            location,
            location_ancestors,
            location_title,
            location_context_menu_index: None,
            mode: Mode::App,
            scroll_opt: None,
            size_opt: Cell::new(None),
            content_height_opt: Cell::new(None),
            viewport_opt: None,
            item_view_size_opt: Cell::new(None),
            edit_location: None,
            edit_location_id: widget::Id::unique(),
            history_i: 0,
            history,
            config,
            thumb_config,
            sort_name,
            sort_direction,
            group_by_opt: None,
            collapsed_groups: FxHashSet::default(),
            focused_group: None,
            group_headers: RefCell::default(),
            gallery: false,
            parent_item_opt: None,
            items_opt: None,
            scrollable_id,
            unfocused_pane: false,
            select_focus: None,
            select_range: None,
            clicked: None,
            dnd_hovered: None,
            selected_clicked: false,
            last_right_click: None,
            search_context: None,
            search_outcome: SearchOutcome::default(),
            search_stopped: false,
            date_time_formatter: date_time_formatter(config.military_time),
            time_formatter: time_formatter(config.military_time),
            window_id,
            large_image_manager: LargeImageManager::new(),
            folder_sizes: RefCell::default(),
            user_names: FxHashMap::default(),
            available_space: None,
            dir_sizes: FxHashMap::default(),
            dir_size_listing: None,
            git_badges: Arc::default(),
        }
    }

    pub fn title(&self) -> String {
        self.location_title.clone()
    }

    pub const fn items_opt(&self) -> Option<&Vec<Item>> {
        self.items_opt.as_ref()
    }

    pub const fn items_opt_mut(&mut self) -> Option<&mut Vec<Item>> {
        self.items_opt.as_mut()
    }

    pub fn set_items(&mut self, items: Vec<Item>) {
        self.record_dir_size_scan(&items);
        self.set_filtered_items(items);
    }

    /// Installs visible rows after the complete scan has been recorded.
    pub(crate) fn set_filtered_items(&mut self, mut items: Vec<Item>) {
        let highlighted = self
            .items_opt
            .as_ref()
            .and_then(|items| items.iter().enumerate().find(|i| i.1.state.highlighted))
            .map(|(i, _)| i);
        let selected = self.selected_locations();
        for item in &mut items {
            item.state.selected = false;
            if let Some(location) = &item.location_opt
                && selected.contains(location)
            {
                item.state.selected = true;
            }
        }
        self.items_opt = Some(items);
        self.relist_folder_sizes();
        self.deselect_collapsed();
        self.check_focused_group();
        if let Some(i) = highlighted
            .zip(self.items_opt.as_mut())
            .and_then(|(h, items)| items.get_mut(h))
        {
            i.state.highlighted = true;
        }
    }

    pub fn cut_selected(&mut self) {
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.cut = item.state.selected;
            }
        }
    }

    pub fn refresh_cut(&mut self, locations: &[PathBuf]) {
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.cut = false;
                if let Some(location_path) = item.location_opt.as_ref().and_then(Location::path_opt)
                    && locations.contains(location_path)
                {
                    item.state.cut = true;
                }
            }
        }
    }

    pub fn selected_locations(&self) -> Vec<Location> {
        if let Some(ref items) = self.items_opt {
            items
                .iter()
                .filter_map(|item| {
                    if item.state.selected {
                        item.location_opt.clone()
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        }
    }

    pub fn select_all(&mut self) {
        let collapsed = self.collapsed_indices();
        self.focused_group = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                if (!self.config.show_hidden && item.hidden) || collapsed.contains(&i) {
                    item.state.selected = false;
                    continue;
                }
                item.state.selected = true;
            }
        }
    }

    /// Selects the shown items for which `select` holds, given their index,
    /// and deselects the others.
    pub fn select_where(&mut self, select: impl Fn(usize, &Item) -> bool) {
        let collapsed = self.collapsed_indices();
        self.select_focus = None;
        self.focused_group = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                let shown = (self.config.show_hidden || !item.hidden) && !collapsed.contains(&i);
                item.state.selected = shown && select(i, item);
                if item.state.selected && self.select_focus.is_none() {
                    self.select_focus = Some(i);
                }
            }
        }
    }

    pub fn select_none(&mut self) -> bool {
        self.select_focus = None;
        let mut had_selection = self.focused_group.take().is_some();
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                if item.state.selected {
                    item.state.selected = false;
                    had_selection = true;
                }
            }
        }
        had_selection
    }

    pub fn select_name(&mut self, name: &str) {
        self.select_focus = None;
        self.focused_group = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = item.name == name;
                if item.state.selected {
                    self.select_focus = Some(i);
                }
            }
        }
        self.reveal_selected();
    }

    /// Selects the first item whose name starts with the given prefix (case-insensitive).
    /// Returns true if an item was selected.
    pub fn select_by_prefix(&mut self, prefix: &str) -> bool {
        let prefix_lower = prefix.to_lowercase();
        if self.group_by() != GroupBy::None {
            return self.select_shown_by_prefix(&prefix_lower);
        }
        let focus = self.select_focus.take();
        // A stored direction for a column that is not shown is not applied
        let forward = self.sort_direction || !self.can_sort_by(self.sort_name);

        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                item.state.selected = false;
            }

            // Determine the start index of the search. When the index is before the currently focused item, it will be
            // considered first, otherwise last. Consider the focused item last when only a single character has been
            // typed, so we eagerly switch focus on the first character and stay on the same item as long as the prefix
            // matches.
            let single_char = prefix_lower.chars().count() == 1;
            let start = if single_char {
                Self::index_after_focus(focus, forward)
            } else {
                Self::index_before_focus(focus, forward)
            };
            self.select_focus =
                Self::select_first_prefix_from_index(&prefix_lower, items, start, forward);

            if self.select_focus.is_some() || single_char {
                return self.select_focus.is_some();
            }

            let mut chars = prefix_lower.chars();
            let Some(first) = chars.next() else {
                log::error!("search term is empty");
                return self.select_focus.is_some();
            };

            if !chars.all(|c| c == first) {
                return self.select_focus.is_some();
            }

            // Search for a single character when all entered characters are the same.
            // This allows cycling through items starting with the same character by repeatedly pressing a key.
            let start = Self::index_after_focus(focus, forward);
            self.select_focus =
                Self::select_first_prefix_from_index(&first.to_string(), items, start, forward);

            return self.select_focus.is_some();
        }
        false
    }

    fn index_before_focus(current_focus: Option<usize>, forward: bool) -> usize {
        current_focus.map_or(0, |i| if forward { i } else { i + 1 })
    }

    fn index_after_focus(current_focus: Option<usize>, forward: bool) -> usize {
        current_focus.map_or(0, |i| if forward { i + 1 } else { i })
    }

    fn select_first_prefix_from_index(
        prefix_lower: &str,
        items: &mut [Item],
        start: usize,
        forward: bool,
    ) -> Option<usize> {
        // Order the search item so they begin at `start`.
        let Some((until, after)) = items.split_at_mut_checked(start) else {
            log::error!(
                "invalid start index {start} for items of length {}",
                items.len()
            );
            return None;
        };
        let search_items = after
            .iter_mut()
            .enumerate()
            .map(|(i, item)| (i + start, item))
            .chain(until.iter_mut().enumerate());

        if forward {
            Self::select_first_prefix_match(prefix_lower, search_items)
        } else {
            Self::select_first_prefix_match(prefix_lower, search_items.rev())
        }
    }

    /// Selects the first item in the given iterator whose name starts with the given prefix.
    ///
    /// The `prefix` must be lowercase.
    fn select_first_prefix_match<'a>(
        prefix: &str,
        items: impl Iterator<Item = (usize, &'a mut Item)>,
    ) -> Option<usize> {
        for (i, item) in items {
            if item.name.to_lowercase().starts_with(prefix) {
                item.state.selected = true;
                return Some(i);
            }
        }
        None
    }

    pub fn select_paths(&mut self, paths: Vec<PathBuf>) {
        self.select_focus = None;
        self.focused_group = None;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = false;
                if let Some(path) = item.path_opt()
                    && paths.contains(path)
                {
                    item.state.selected = true;
                    self.select_focus = Some(i);
                }
            }
        }
        self.reveal_selected();
    }

    fn select_position(&mut self, row: usize, col: usize, mod_shift: bool) -> bool {
        let mut start = (row, col);
        let mut end = (row, col);
        if mod_shift {
            if self.select_focus.is_none() || self.select_range.is_none() {
                // Set select range to initial state if necessary
                self.select_range = self.select_focus.map(|i| (i, i));
            }

            if let Some(pos) = self.select_range_start_pos_opt() {
                if pos.0 < row || (pos.0 == row && pos.1 < col) {
                    start = pos;
                } else {
                    end = pos;
                }
            }
        }

        let mut found = false;
        if let Some(ref mut items) = self.items_opt {
            for (i, item) in items.iter_mut().enumerate() {
                item.state.selected = false;
                let pos = match item.state.pos_opt.get() {
                    Some(some) => some,
                    None => continue,
                };
                if pos.0 < start.0 || (pos.0 == start.0 && pos.1 < start.1) {
                    // Before start
                    continue;
                }
                if pos.0 > end.0 || (pos.0 == end.0 && pos.1 > end.1) {
                    // After end
                    continue;
                }
                if pos == (row, col) {
                    // Update focus if this is what we wanted to select
                    self.select_focus = Some(i);
                    self.select_range = if mod_shift {
                        self.select_range.map(|r| (r.0, i))
                    } else {
                        Some((i, i))
                    };
                    found = true;
                }
                item.state.selected = true;
            }
        }
        found
    }

    pub fn select_rect(&mut self, rect: Rectangle, mod_ctrl: bool, mod_shift: bool) {
        if let Some(ref mut items) = self.items_opt {
            for item in items.iter_mut() {
                let was_overlapped = item.state.overlaps_drag_rect;
                item.state.overlaps_drag_rect = item
                    .state
                    .rect_opt
                    .get()
                    .is_some_and(|r| r.intersects(&rect));

                item.state.selected = if mod_ctrl || mod_shift {
                    if was_overlapped == item.state.overlaps_drag_rect {
                        item.state.selected
                    } else {
                        !item.state.selected
                    }
                } else {
                    item.state.overlaps_drag_rect
                };
            }
        }
    }

    pub fn select_focus_id(&self) -> Option<widget::Id> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_focus?)?;
        Some(item.state.button_id.clone())
    }

    fn select_focus_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_focus?)?;
        item.state.pos_opt.get()
    }

    fn dehighlight_all(&mut self) {
        if let Some(items) = self.items_opt.as_mut() {
            for item in items.iter_mut() {
                item.state.highlighted = false;
            }
        }
    }

    pub(crate) fn select_focus_scroll(&mut self) -> Option<AbsoluteOffset> {
        let rect = match &self.focused_group {
            Some(key) => self.header_rect(key)?,
            None => {
                let items = self.items_opt.as_ref()?;
                items.get(self.select_focus?)?.state.rect_opt.get()?
            }
        };
        // The first item of a section is shown together with its header
        let top = self
            .group_headers
            .borrow()
            .iter()
            .find(|(_, header)| (header.y + header.height + 1.0 - rect.y).abs() < 0.5)
            .map_or(rect.y, |(_, header)| header.y);

        let visible_rect = {
            let point = match self.scroll_opt {
                Some(offset) => Point::new(0.0, offset.y),
                None => Point::new(0.0, 0.0),
            };
            let size = self
                .item_view_size_opt
                .get()
                .unwrap_or_else(|| Size::new(0.0, 0.0));
            Rectangle::new(point, size)
        };

        if top < visible_rect.y {
            // Scroll up to rect
            self.scroll_opt = Some(AbsoluteOffset { x: 0.0, y: top });
            self.scroll_opt
        } else if (rect.y + rect.height) > (visible_rect.y + visible_rect.height) {
            // Scroll down to rect
            self.scroll_opt = Some(AbsoluteOffset {
                x: 0.0,
                y: rect.y + rect.height - visible_rect.height,
            });
            self.scroll_opt
        } else {
            // Do not scroll
            None
        }
    }

    fn rows_per_page(&self) -> usize {
        let viewport_height = self.item_view_size_opt.get().map_or(0.0, |s| s.height);
        let row_height = self
            .select_focus
            .and_then(|i| self.items_opt.as_ref()?.get(i))
            .and_then(|item| item.state.rect_opt.get())
            .map_or(0.0, |r| r.height);
        if row_height > 0.0 && viewport_height > 0.0 {
            (viewport_height / row_height).floor() as usize
        } else {
            1
        }
    }

    fn select_range_start_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let item = items.get(self.select_range.map(|r| r.0)?)?;
        item.state.pos_opt.get()
    }

    fn select_first_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let mut first = None;
        for item in items {
            if !item.state.selected {
                continue;
            }

            let (row, col) = match item.state.pos_opt.get() {
                Some(some) => some,
                None => continue,
            };

            first = Some(match first {
                Some((first_row, first_col)) => match row.cmp(&first_row) {
                    Ordering::Less => (row, col),
                    Ordering::Equal => (row, col.min(first_row)),
                    Ordering::Greater => (first_row, first_col),
                },
                None => (row, col),
            });
        }
        first
    }

    fn select_last_pos_opt(&self) -> Option<(usize, usize)> {
        let items = self.items_opt.as_ref()?;
        let mut last = None;
        for item in items {
            if !item.state.selected {
                continue;
            }

            let (row, col) = match item.state.pos_opt.get() {
                Some(some) => some,
                None => continue,
            };

            last = Some(match last {
                Some((last_row, last_col)) => match row.cmp(&last_row) {
                    Ordering::Greater => (row, col),
                    Ordering::Equal => (row, col.max(last_row)),
                    Ordering::Less => (last_row, last_col),
                },
                None => (row, col),
            });
        }
        last
    }

    fn trigger_async_decode(&mut self) -> Vec<Command> {
        // Only trigger decode in gallery mode for the currently selected image
        if !self.gallery {
            return Vec::new();
        }

        let Some(index) = self.select_focus else {
            return Vec::new();
        };

        let Some(items) = &self.items_opt else {
            return Vec::new();
        };

        let Some(item) = items.get(index) else {
            return Vec::new();
        };

        let Some(ItemThumbnail::Image(_, original_dims)) = &item.thumbnail_opt else {
            return Vec::new();
        };

        if let Some((w, h)) = original_dims
            && !should_use_tiling(*w, *h)
        {
            return Vec::new();
        }

        let Some(path) = item.path_opt() else {
            return Vec::new();
        };

        // Clone path to avoid borrow checker issues
        let path = path.to_path_buf();

        // Get display size for adaptive resolution
        let display_dimensions = self
            .size_opt
            .get()
            .map(|size| (size.width as u32, size.height as u32));

        // Try to decode the image using LargeImageManager with adaptive resolution
        let (should_decode, target_dimensions, generation) = self
            .large_image_manager
            .try_decode(&path, display_dimensions);
        if should_decode {
            vec![Command::Iced(
                cosmic::iced::Task::perform(
                    decode_large_image(path, target_dimensions),
                    move |result| {
                        result
                            .map(|(path, width, height, pixels)| {
                                Message::ImageDecoded(
                                    path,
                                    width,
                                    height,
                                    pixels,
                                    display_dimensions,
                                    generation,
                                )
                            })
                            .unwrap_or_else(|| Message::AutoScroll(None))
                    },
                )
                .into(),
            )]
        } else {
            Vec::new()
        }
    }

    /// Adds the results the search sent to the items; once `finished`, all
    /// of them, and the search is no longer running.
    fn take_search_results(&mut self, finished: bool, latency: Duration) {
        if let Some(context) = &mut self.search_context {
            if let Some(items) = &mut self.items_opt {
                if finished || context.ready.take() {
                    let start = Instant::now();
                    while let Ok(search_item) = context.results_rx.try_recv() {
                        //TODO: combine this with column_sort logic, they must match!
                        let index = if let SearchItem::Path(_, _, ref metadata) = search_item {
                            let item_modified = metadata.modified().ok();
                            match items.binary_search_by(|other| {
                                item_modified.cmp(&other.metadata.modified())
                            }) {
                                Ok(index) => index,
                                Err(index) => index,
                            }
                        } else {
                            items.len()
                        };

                        if index < MAX_SEARCH_RESULTS {
                            //TODO: use correct IconSizes
                            let item = item_from_search_item(search_item, IconSizes::default());
                            items.insert(index, item);
                        }
                        // Ensure that updates make it to the GUI in a timely manner
                        if !finished && start.elapsed() >= latency {
                            break;
                        }
                    }
                }
                if items.len() >= MAX_SEARCH_RESULTS {
                    items.truncate(MAX_SEARCH_RESULTS);
                    if let Some(last_modified) =
                        items.last().and_then(|item| item.metadata.modified())
                    {
                        *context.last_modified_opt.write().unwrap() = Some(last_modified);
                    }
                }
                // A producer may have finished sending its batch while the
                // search itself is still running. The remaining rows need
                // their own wakeup, even if nothing else is sent.
                if !finished && !context.results_rx.is_empty() {
                    context.ready.signal();
                }
            } else {
                log::warn!("search ready but items array is empty");
            }
        }
        if finished {
            self.search_context = None;
        }
    }

    /// The running search of this tab, if it reads file contents.
    pub fn search_activity(&self) -> Option<SearchActivity> {
        let context = self.search_context.as_ref().filter(|c| c.reads_contents)?;
        let Location::Search(scope, term, ..) = &self.location else {
            return None;
        };
        Some(SearchActivity {
            scope: scope.clone(),
            term: term.clone(),
            checked: context.progress.checked(),
            read: context.progress.read(),
            found: self.items_opt.as_ref().map_or(0, Vec::len),
        })
    }

    /// Marks the search of this tab as running without starting it, and
    /// returns its progress to count with.
    #[cfg(test)]
    pub(crate) fn begin_search_for_test(&mut self) -> Arc<SearchProgress> {
        let (_, results_rx) = mpsc::channel(1);
        let progress = Arc::new(SearchProgress::default());
        if self.items_opt.is_none() {
            self.items_opt = Some(Vec::new());
        }
        self.search_context = Some(SearchContext {
            results_rx,
            ready: Arc::default(),
            last_modified_opt: Arc::default(),
            progress: progress.clone(),
            reads_contents: SearchQuery::parse(match &self.location {
                Location::Search(_, term, ..) => term,
                _ => "",
            })
            .is_some_and(|query| query.searches_contents()),
        });
        progress
    }

    /// Whether this tab shows a search that can be kept in the sidebar.
    pub fn can_save_search(&self) -> bool {
        matches!(self.mode, Mode::App)
            && matches!(&self.location, Location::Search(_, term, ..) if !term.trim().is_empty())
    }

    /// Whether this tab shows the partial results of a stopped search.
    pub fn search_stopped(&self) -> bool {
        self.search_stopped && matches!(self.location, Location::Search(..))
    }

    pub fn change_location(&mut self, location: &Location, history_i_opt: Option<usize>) {
        self.change_location_with_history(location, history_i_opt, true);
    }

    /// Changes location, optionally keeping consecutive entries for the same folder.
    pub(crate) fn change_location_with_history(
        &mut self,
        location: &Location,
        history_i_opt: Option<usize>,
        compact_history: bool,
    ) {
        let normalized = location.normalize();
        // Reloading a search creates a new scan identity even for the same query.
        let same_search = matches!(
            (&self.location, &normalized),
            (Location::Search(old_root, old_term, ..), Location::Search(root, term, ..))
                if old_root == root && old_term == term
        );
        if self.location != normalized {
            if !same_search {
                self.dir_sizes.clear();
                self.dir_size_listing = None;
            }
            self.group_by_opt = None;
            self.reset_groups();
        }
        self.location = normalized;
        self.location_ancestors = self.location.ancestors();
        self.location_title = self.location.title();
        self.edit_location = None;
        self.items_opt = None;
        self.scroll_opt = None;
        self.select_focus = None;
        self.search_context = None;
        self.search_outcome = SearchOutcome::default();
        self.search_stopped = false;
        self.folder_sizes.get_mut().stop();
        if let Some(history_i) = history_i_opt {
            // Navigating in history
            self.history_i = history_i;
        } else {
            self.history.truncate(self.history_i + 1);

            // Compact consecutive matching paths
            if compact_history {
                let mut remove = false;
                if let Some(last_location) = self.history.last() {
                    if let Location::Network(last_uri, ..) = last_location
                        && let Location::Network(uri, ..) = location
                    {
                        remove = last_uri == uri;
                    } else if let Some(last_path) = last_location.path_opt()
                        && let Some(path) = location.path_opt()
                    {
                        remove = last_path == path;
                    }
                }
                if remove {
                    self.history.pop();
                }
            }

            // Append to the history and make the new entry current
            self.history_i = self.history.len();
            self.history.push(location.clone());
        }
    }

    pub fn update(&mut self, message: Message, modifiers: Modifiers) -> Vec<Command> {
        let mut commands = Vec::new();
        let mut cd = None;
        let mut history_i_opt = None;
        let mod_ctrl = modifiers.contains(Modifiers::CTRL) && self.mode.multiple();
        let mod_shift = modifiers.contains(Modifiers::SHIFT) && self.mode.multiple();
        match message {
            Message::AddNetworkDrive => {
                commands.push(Command::AddNetworkDrive);
            }
            Message::AutoScroll(auto_scroll) => {
                commands.push(Command::AutoScroll(auto_scroll));
            }
            Message::ClickRelease(click_i_opt) => {
                // Single click to open.
                if !mod_ctrl && self.config.single_click {
                    let mut paths_to_open = Vec::new();
                    if let Some(ref mut items) = self.items_opt {
                        for (i, item) in items.iter_mut().enumerate() {
                            if Some(i) == click_i_opt {
                                if let Some(location) = &item.location_opt {
                                    if item.metadata.is_dir() {
                                        cd = Some(location.clone());
                                    } else if let Some(path) = location.path_opt() {
                                        paths_to_open.push(path.clone());
                                    } else {
                                        log::warn!("no path for item {item:?}");
                                    }
                                } else {
                                    log::warn!("no location for item {item:?}");
                                }
                            }
                        }
                    }
                    if !paths_to_open.is_empty() {
                        commands.push(Command::OpenFile(paths_to_open));
                    }
                }

                if click_i_opt != self.clicked.take()
                    && let Some(ref mut items) = self.items_opt
                {
                    for (i, item) in items.iter_mut().enumerate() {
                        if mod_ctrl {
                            if Some(i) == click_i_opt && item.state.selected {
                                item.state.selected = false;
                                self.select_range = None;
                            }
                        } else if Some(i) != click_i_opt {
                            item.state.selected = false;
                        }
                    }
                }
            }
            Message::DragEnd => {
                self.clicked = None;
            }
            Message::DoubleClick(click_i_opt) => {
                if let Some(clicked_item) = self
                    .items_opt
                    .as_ref()
                    .and_then(|items| click_i_opt.and_then(|click_i| items.get(click_i)))
                {
                    if let Some(location) = &clicked_item.location_opt {
                        if clicked_item.metadata.is_dir() {
                            cd = Some(location.clone());
                        } else if let Some(path) = location.path_opt() {
                            commands.push(Command::OpenFile(vec![path.clone()]));
                        } else {
                            log::warn!("no path for item {clicked_item:?}");
                        }
                    } else {
                        log::warn!("no location for item {clicked_item:?}");
                    }
                } else {
                    log::warn!("no item for click index {click_i_opt:?}");
                }
            }
            Message::Click(click_i_opt) => {
                self.selected_clicked = false;
                self.edit_location = None;
                self.focused_group = None;
                if click_i_opt.is_none() {
                    self.clicked = click_i_opt;
                }

                if mod_shift {
                    if let Some(click_i) = click_i_opt {
                        self.select_range = self
                            .select_range
                            .map_or(Some((click_i, click_i)), |r| Some((r.0, click_i)));
                        if let Some(range) = self.select_range {
                            let range_min = range.0.min(range.1);
                            let range_max = range.0.max(range.1);
                            // A sorted tab's items can't be linearly selected
                            // Let's say we have:
                            // index | file
                            // 0     | file0
                            // 1     | file1
                            // 2     | file2
                            // This is both the default sort and internal ordering
                            // When sorted it may be displayed as:
                            // 1     | file1
                            // 0     | file0
                            // 2     | file2
                            // However, the internal ordering is still the same thus
                            // linearly selecting items doesn't work. Shift selecting
                            // file0 and file2 would select indices 0 to 2 when it should
                            // select indices 0 AND 2 from items_opt
                            let mut indices: Vec<_> = self
                                .column_sort()
                                .map(|sorted| sorted.into_iter().map(|(i, _)| i).collect())
                                .unwrap_or_else(|| {
                                    let len = self
                                        .items_opt
                                        .as_deref()
                                        .map(<[Item]>::len)
                                        .unwrap_or_default();
                                    (0..len).collect()
                                });
                            let collapsed = self.collapsed_indices();
                            indices.retain(|i| !collapsed.contains(i));

                            // Find the true indices for the min and max element w.r.t.
                            // a sorted tab.
                            let min = indices
                                .iter()
                                .copied()
                                .position(|offset| offset == range_min)
                                .unwrap_or_default();
                            // We can't skip `min_real` elements here because the index of
                            // `max` may actually be before `min` in a sorted tab
                            let max = indices
                                .iter()
                                .copied()
                                .position(|offset| offset == range_max)
                                .unwrap_or(indices.len());
                            let min_real = min.min(max);
                            let max_real = max.max(min);

                            if let Some(ref mut items) = self.items_opt {
                                for index in indices
                                    .into_iter()
                                    .skip(min_real)
                                    .take(max_real - min_real + 1)
                                {
                                    if let Some(item) = items.get_mut(index) {
                                        if item.hidden {
                                            if self.config.show_hidden {
                                                item.state.selected = true;
                                            }
                                        } else {
                                            item.state.selected = true;
                                        }
                                    }
                                }
                            }
                        }
                        self.clicked = click_i_opt;
                        self.select_focus = click_i_opt;
                        self.selected_clicked = true;
                    }
                } else {
                    let dont_unset = mod_ctrl
                        || self.column_sort().is_some_and(|l| {
                            l.iter()
                                .any(|&(e_i, e)| Some(e_i) == click_i_opt && e.state.selected)
                        });
                    if let Some(ref mut items) = self.items_opt {
                        for (i, item) in items.iter_mut().enumerate() {
                            if Some(i) == click_i_opt {
                                // Filter out selection if it does not match dialog kind
                                if let Mode::Dialog(dialog) = &self.mode {
                                    let item_is_dir = item.metadata.is_dir();
                                    if item_is_dir != dialog.is_dir() {
                                        // Allow selecting folder if dialog is for files to make it
                                        // possible to double click
                                        //TODO: clear any other selection when selecting a folder
                                        if !item_is_dir {
                                            continue;
                                        }
                                    }
                                }
                                if !item.state.selected {
                                    self.clicked = click_i_opt;
                                    item.state.selected = true;
                                }
                                self.select_range = Some((i, i));
                                self.select_focus = click_i_opt;
                                self.selected_clicked = true;
                            } else if !dont_unset && item.state.selected {
                                self.clicked = click_i_opt;
                                item.state.selected = false;
                            }
                        }
                    }
                }
            }
            Message::Config(config) => {
                // View is preserved for existing tabs
                let view = self.config.view;
                let military_time_changed = self.config.military_time != config.military_time;
                let show_hidden_changed = self.config.show_hidden != config.show_hidden;
                let sorted_column_hidden = view == View::List
                    && self.columns_customizable()
                    && self.config.columns.shows(self.sort_name)
                    && !config.columns.shows(self.sort_name);
                let group_by = self.group_by();
                self.config = config;
                self.config.view = view;
                if self.group_by() != group_by {
                    self.reset_groups();
                }
                // Switching back to list view must not leave collapsed items selected
                self.deselect_collapsed();
                if sorted_column_hidden {
                    self.sort_name = HeadingOptions::Name;
                    self.sort_direction = true;
                    commands.push(Command::SetSort(
                        self.location.normalize().to_string(),
                        self.sort_name,
                        self.sort_direction,
                    ));
                }
                if military_time_changed {
                    self.date_time_formatter = date_time_formatter(self.config.military_time);
                    self.time_formatter = time_formatter(self.config.military_time);
                }
                if show_hidden_changed && let Location::Search(path, term, ..) = &self.location {
                    cd = Some(Location::Search(
                        path.clone(),
                        term.clone(),
                        self.config.show_hidden,
                        Instant::now(),
                    ));
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        item.state.highlighted = false;
                    }
                }
            }
            Message::ContextAction(action) => {
                commands.push(Command::Action(action));
            }
            Message::RunContextAction(action) => {
                commands.push(Command::RunContextAction(action));
            }
            Message::RightClickBackground => {
                self.edit_location = None;
                self.focused_group = None;

                //TODO: hack for clearing selecting when right clicking empty space
                if self.last_right_click.take().is_none()
                    && let Some(ref mut items) = self.items_opt
                {
                    for item in items.iter_mut() {
                        item.state.selected = false;
                    }
                }
            }
            Message::Surface(action) => {
                commands.push(Command::Surface(action));
            }
            Message::LocationContextMenuIndex(index) => {
                self.location_context_menu_index = index;
            }
            Message::LocationMenuAction(action) => {
                let path_for_index = |ancestor_index| {
                    self.location
                        .path_opt()
                        .and_then(|path| path.ancestors().nth(ancestor_index))
                        .map(Path::to_path_buf)
                };
                match action {
                    LocationMenuAction::OpenInNewTab(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::OpenInNewTab(path));
                        }
                    }
                    LocationMenuAction::OpenInNewWindow(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::OpenInNewWindow(path));
                        }
                    }
                    LocationMenuAction::Preview(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            //TODO: blocking code, run in command
                            match item_from_path(&path, IconSizes::default()) {
                                Ok(item) => {
                                    commands.push(Command::Preview(PreviewKind::Custom(
                                        PreviewItem(Box::new(item)),
                                    )));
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
                    LocationMenuAction::AddToSidebar(ancestor_index) => {
                        if let Some(path) = path_for_index(ancestor_index) {
                            commands.push(Command::AddToSidebar(path));
                        } else {
                            log::warn!(
                                "no ancestor {ancestor_index} for location {:?}",
                                self.location
                            );
                        }
                    }
                }
            }
            Message::Drag(rect_opt) => {
                if let Some(rect) = rect_opt {
                    self.focused_group = None;
                    if self.mode.multiple() {
                        self.select_rect(rect, mod_ctrl, mod_shift);
                    }
                    if self.select_focus.take().is_some() {
                        // Unfocus currently focused button
                        commands.push(Command::Iced(
                            widget::button::focus(widget::Id::unique()).into(),
                        ));
                    }
                }
            }
            Message::EditLocation(edit_location) => {
                self.edit_location = edit_location;
                if self.edit_location.is_some() {
                    commands.push(Command::Iced(
                        widget::text_input::focus(self.edit_location_id.clone()).into(),
                    ));
                }
            }
            Message::EditLocationComplete(selected) => {
                if let Some(mut edit_location) = self.edit_location.take()
                    && !matches!(edit_location.location, Location::Network(..))
                {
                    edit_location.selected = Some(selected);
                    cd = edit_location.resolve();
                }
            }
            Message::EditLocationEnable => {
                commands.push(Command::Iced(
                    widget::text_input::focus(self.edit_location_id.clone()).into(),
                ));
                self.edit_location = Some(self.location.clone().into());
            }
            Message::EditLocationSubmit => {
                if let Some(mut edit_location) = self.edit_location.take() {
                    let typed_opt = match &edit_location.location {
                        Location::Path(path) => path.to_str().map(str::to_string),
                        Location::Network(uri, ..) => Some(uri.clone()),
                        _ => None,
                    };
                    let mut typed_uri = false;
                    if let Some(typed) = typed_opt {
                        match typed.trim().parse::<url::Url>() {
                            Ok(url) if url.scheme() != "file" && url.has_host() => {
                                let uri = url.as_str().to_string();
                                edit_location =
                                    Location::Network(uri.clone(), uri, None).normalize().into();
                                typed_uri = true;
                            }
                            Err(_) if matches!(edit_location.location, Location::Network(..)) => {
                                edit_location =
                                    Location::Path(PathBuf::from(typed)).normalize().into();
                            }
                            _ => {}
                        }
                    }

                    // Select first completion if current location does not exist
                    if edit_location.selected.is_none()
                        && edit_location
                            .completions
                            .as_ref()
                            .is_some_and(|completions| !completions.is_empty())
                        && edit_location
                            .location
                            .path_opt()
                            .is_some_and(|path| !path.exists())
                    {
                        edit_location.selected = Some(0);
                    }

                    cd = edit_location.resolve();
                    if cd.is_none() && typed_uri {
                        cd = Some(edit_location.location);
                    }
                }
            }
            Message::EditLocationTab => {
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(!modifiers.contains(Modifiers::SHIFT));
                }
            }
            Message::OpenInNewTab(path) => {
                commands.push(Command::OpenInNewTab(path));
            }
            Message::ClearRecents => {
                commands.push(Command::ClearRecents);
            }
            Message::EmptyTrash => {
                commands.push(Command::EmptyTrash);
            }
            #[cfg(feature = "desktop")]
            Message::ExecEntryAction(path, action) => {
                let lang_id = crate::localize::LANGUAGE_LOADER.current_language();
                let language = lang_id.language.as_str();
                match path.map_or_else(
                    || {
                        let items = self.items_opt.as_deref()?;
                        items
                            .iter()
                            .find(|&item| item.state.selected)
                            .and_then(|item| {
                                let location = item.location_opt.as_ref()?;
                                let path = location.path_opt()?;
                                cosmic::desktop::load_desktop_file(&[language.into()], path.into())
                            })
                    },
                    |path| cosmic::desktop::load_desktop_file(&[language.into()], path),
                ) {
                    Some(entry) => commands.push(Command::ExecEntryAction(entry, action)),
                    None => log::warn!("Invalid desktop entry path passed to ExecEntryAction"),
                }
            }
            Message::Gallery(gallery) => {
                self.gallery = gallery;

                if gallery {
                    commands.extend(self.trigger_async_decode());
                }
            }
            Message::GalleryPrevious | Message::GalleryNext => {
                let mut pos_opt = None;
                if let Some(mut indices) = self.column_sort() {
                    if matches!(message, Message::GalleryPrevious) {
                        indices.reverse();
                    }
                    let mut found = false;
                    for (index, item) in indices {
                        if self.select_focus.is_none() {
                            found = true;
                        }
                        if self.select_focus == Some(index) {
                            found = true;
                            continue;
                        }
                        if found && item.can_gallery() {
                            pos_opt = item.state.pos_opt.get();
                            if pos_opt.is_some() {
                                break;
                            }
                        }
                    }
                }
                if let Some((row, col)) = pos_opt {
                    self.select_position(row, col, mod_shift);

                    commands.extend(self.trigger_async_decode());
                }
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
                }
            }
            Message::GalleryToggle => {
                if let Some(indices) = self.column_sort() {
                    for (_, item) in &indices {
                        if item.state.selected && item.can_gallery() {
                            self.gallery = !self.gallery;

                            if self.gallery {
                                commands.extend(self.trigger_async_decode());
                            }
                            break;
                        }
                    }
                }
            }
            Message::GoNext => {
                if let Some(history_i) = self.history_i.checked_add(1)
                    && let Some(location) = self.history.get(history_i)
                {
                    cd = Some(location.clone());
                    history_i_opt = Some(history_i);
                }
            }
            Message::GoPrevious => {
                if let Some(history_i) = self.history_i.checked_sub(1)
                    && let Some(location) = self.history.get(history_i)
                {
                    cd = Some(location.clone());
                    history_i_opt = Some(history_i);
                }
            }
            Message::ItemDown => {
                self.dehighlight_all();
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(true);
                } else if self.gallery {
                    commands.append(&mut self.update(Message::GalleryNext, modifiers));
                } else if self.group_by() != GroupBy::None {
                    commands.append(&mut self.navigate_groups(Motion::Down, mod_shift));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_last_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select last item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        //TODO: Shift modifier should select items in between
                        // Try to select item in next row
                        if !self.select_position(row + 1, col, mod_shift) {
                            // Ensure current item is still selected if there are no other items
                            self.select_position(row, col, mod_shift);
                        }
                    } else {
                        self.select_position(0, 0, mod_shift);
                    }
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
                    }
                }
            }
            Message::ItemPageDown if self.group_by() != GroupBy::None => {
                self.dehighlight_all();
                commands.append(&mut self.navigate_groups(Motion::PageDown, mod_shift));
            }
            Message::ItemPageDown => {
                self.dehighlight_all();
                if let Some((row, col)) = self.select_focus_pos_opt().or(self.select_last_pos_opt())
                {
                    if self.select_focus.is_none() {
                        self.select_position(row, col, mod_shift);
                    }

                    let rows_per_page = self.rows_per_page().max(1);
                    let target_row = row.saturating_add(rows_per_page);

                    if !self.select_position(target_row, col, mod_shift) {
                        // Fall back to the last item at or before target_row
                        let best = self.items_opt.as_ref().and_then(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.state.pos_opt.get())
                                .filter(|(r, _)| *r <= target_row)
                                .max()
                        });
                        if let Some((best_row, best_col)) = best {
                            self.select_position(best_row, best_col, mod_shift);
                        }
                    }
                } else {
                    self.select_position(0, 0, mod_shift);
                }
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
                }
            }
            Message::ItemPageUp if self.group_by() != GroupBy::None => {
                self.dehighlight_all();
                commands.append(&mut self.navigate_groups(Motion::PageUp, mod_shift));
            }
            Message::ItemPageUp => {
                self.dehighlight_all();
                if let Some((row, col)) =
                    self.select_focus_pos_opt().or(self.select_first_pos_opt())
                {
                    if self.select_focus.is_none() {
                        self.select_position(row, col, mod_shift);
                    }

                    let rows_per_page = self.rows_per_page().max(1);
                    let target_row = row.saturating_sub(rows_per_page);

                    if !self.select_position(target_row, col, mod_shift) {
                        // Fall back to the first item at or after target_row
                        let best = self.items_opt.as_ref().and_then(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.state.pos_opt.get())
                                .filter(|(r, _)| *r >= target_row)
                                .min()
                        });
                        if let Some((best_row, best_col)) = best {
                            self.select_position(best_row, best_col, mod_shift);
                        }
                    }
                } else {
                    self.select_position(0, 0, mod_shift);
                }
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
                }
            }
            Message::ItemLeft => {
                self.dehighlight_all();
                if self.gallery {
                    commands.append(&mut self.update(Message::GalleryPrevious, modifiers));
                } else if self.group_by() != GroupBy::None {
                    commands.append(&mut self.navigate_groups(Motion::Left, mod_shift));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_first_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select first item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        // Try to select previous item in current row
                        if !col
                            .checked_sub(1)
                            .is_some_and(|col| self.select_position(row, col, mod_shift))
                        {
                            // Try to select last item in previous row
                            if !row.checked_sub(1).is_some_and(|row| {
                                let mut col = 0;
                                if let Some(ref items) = self.items_opt {
                                    for item in items {
                                        match item.state.pos_opt.get() {
                                            Some((item_row, item_col)) if item_row == row => {
                                                col = col.max(item_col);
                                            }
                                            _ => continue,
                                        }
                                    }
                                }
                                self.select_position(row, col, mod_shift)
                            }) {
                                // Ensure current item is still selected if there are no other items
                                self.select_position(row, col, mod_shift);
                            }
                        }
                    } else {
                        self.select_position(0, 0, mod_shift);
                    }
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
                    }
                }
            }
            Message::ItemRight => {
                self.dehighlight_all();
                if self.gallery {
                    commands.append(&mut self.update(Message::GalleryNext, modifiers));
                } else if self.group_by() != GroupBy::None {
                    commands.append(&mut self.navigate_groups(Motion::Right, mod_shift));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_last_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select last item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }
                        // Try to select next item in current row
                        if !self.select_position(row, col + 1, mod_shift) {
                            // Try to select first item in next row
                            if !self.select_position(row + 1, 0, mod_shift) {
                                // Ensure current item is still selected if there are no other items
                                self.select_position(row, col, mod_shift);
                            }
                        }
                    } else {
                        self.select_position(0, 0, mod_shift);
                    }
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
                    }
                }
            }
            Message::ItemUp => {
                self.dehighlight_all();
                if let Some(edit_location) = &mut self.edit_location {
                    edit_location.select(false);
                } else if self.gallery {
                    commands.append(&mut self.update(Message::GalleryPrevious, modifiers));
                } else if self.group_by() != GroupBy::None {
                    commands.append(&mut self.navigate_groups(Motion::Up, mod_shift));
                } else {
                    if let Some((row, col)) =
                        self.select_focus_pos_opt().or(self.select_first_pos_opt())
                    {
                        if self.select_focus.is_none() {
                            // Select first item in current selection to focus it.
                            self.select_position(row, col, mod_shift);
                        }

                        //TODO: Shift modifier should select items in between
                        // Try to select item in last row
                        if !row
                            .checked_sub(1)
                            .is_some_and(|row| self.select_position(row, col, mod_shift))
                        {
                            // Ensure current item is still selected if there are no other items
                            self.select_position(row, col, mod_shift);
                        }
                    } else {
                        self.select_position(0, 0, mod_shift);
                    }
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
                    }
                }
            }
            Message::Location(location) => {
                // Workaround to support favorited files
                match &location {
                    Location::Path(path) => {
                        if path.is_dir() {
                            cd = Some(location);
                        } else {
                            commands.push(Command::OpenFile(vec![path.clone()]));
                        }
                    }
                    _ => {
                        cd = Some(location);
                    }
                }
            }
            Message::LocationUp => {
                // Sets location to the path's parent
                // Does nothing if path is root or location is Trash
                if let Location::Path(ref path) = self.location
                    && let Some(parent) = path.parent()
                {
                    cd = Some(Location::Path(parent.to_owned()));
                }
            }
            // Enter on a section header
            Message::Open(None) if self.focused_group.is_some() => {
                if let Some(key) = self.focused_group.clone() {
                    self.toggle_group(key);
                }
            }
            Message::Open(path_opt) => {
                match path_opt {
                    Some(path) => {
                        if path.is_dir() {
                            cd = Some(Location::Path(path));
                        } else {
                            commands.push(Command::OpenFile(vec![path]));
                        }
                    }
                    // Open selected items
                    None => {
                        enum ResolveResult {
                            Open(Option<PathBuf>),
                            OpenInTab(Option<PathBuf>),
                            OpenTrash,
                            OpenProperties,
                            Cd(Location),
                            Skip,
                        }
                        fn resolve_item(
                            item: &Item,
                            mode: &Mode,
                            is_only_one_selected: bool,
                        ) -> ResolveResult {
                            if !item.state.selected {
                                return ResolveResult::Skip;
                            }

                            let location = match &item.location_opt {
                                Some(l) => l,
                                None => return ResolveResult::OpenProperties,
                            };

                            let path_opt = location.path_opt();

                            if item.metadata.is_dir() {
                                match mode {
                                    Mode::App => {
                                        if is_only_one_selected {
                                            ResolveResult::Cd(location.clone())
                                        } else {
                                            ResolveResult::OpenInTab(path_opt.cloned())
                                        }
                                    }
                                    Mode::Desktop => match location {
                                        Location::Trash => ResolveResult::OpenTrash,
                                        _ => ResolveResult::Open(path_opt.cloned()),
                                    },
                                    Mode::Dialog(_) => {
                                        if is_only_one_selected {
                                            ResolveResult::Cd(location.clone())
                                        } else {
                                            ResolveResult::Skip
                                        }
                                    }
                                }
                            } else {
                                ResolveResult::Open(path_opt.cloned())
                            }
                        }
                        let mut open_files = Vec::new();
                        if let Some(items) = self.items_opt.as_ref() {
                            let selected_count = items.iter().filter(|i| i.state.selected).count();

                            for item in items.iter() {
                                match resolve_item(item, &self.mode, selected_count == 1) {
                                    ResolveResult::Open(Some(p)) => open_files.push(p),
                                    ResolveResult::OpenInTab(Some(p)) => {
                                        commands.push(Command::OpenInNewTab(p))
                                    }
                                    ResolveResult::Cd(loc) => cd = Some(loc),
                                    ResolveResult::OpenTrash => commands.push(Command::OpenTrash),
                                    ResolveResult::OpenProperties => {}
                                    _ => {}
                                }
                            }
                        }
                        if !open_files.is_empty() {
                            commands.push(Command::OpenFile(open_files));
                        }
                    }
                }
            }
            Message::Reload => {
                self.refresh_dir_sizes();
                let selected_paths = self
                    .selected_locations()
                    .into_iter()
                    .filter_map(Location::into_path_opt)
                    .collect();
                let location = self.location.clone();
                self.change_location(&location, None);
                commands.push(Command::ChangeLocation(
                    self.title(),
                    location,
                    Some(selected_paths),
                ));
            }
            Message::RightClick(_point_opt, click_i_opt) => {
                self.focused_group = None;
                if mod_ctrl || mod_shift {
                    self.update(Message::Click(click_i_opt), modifiers);
                }
                if let Some(ref mut items) = self.items_opt
                    && !click_i_opt
                        .is_some_and(|click_i| items.get(click_i).is_some_and(|x| x.state.selected))
                {
                    // If item not selected, clear selection on other items
                    for (i, item) in items.iter_mut().enumerate() {
                        item.state.selected = Some(i) == click_i_opt;
                    }
                }
                //TODO: hack for clearing selecting when right clicking empty space
                self.last_right_click = click_i_opt;
            }
            Message::MiddleClick(click_i) => {
                self.focused_group = None;
                if mod_ctrl || mod_shift {
                    self.update(Message::Click(Some(click_i)), modifiers);
                } else {
                    if let Some(ref mut items) = self.items_opt {
                        for (i, item) in items.iter_mut().enumerate() {
                            item.state.selected = i == click_i;
                        }
                        self.select_range = Some((click_i, click_i));
                    }
                    if let Some(clicked_item) =
                        self.items_opt.as_ref().and_then(|items| items.get(click_i))
                    {
                        if let Some(path) = clicked_item.path_opt() {
                            if clicked_item.metadata.is_dir() {
                                commands.push(Command::OpenInNewTab(path.clone()));
                            } else {
                                commands.push(Command::OpenFile(vec![path.clone()]));
                            }
                        } else {
                            log::warn!("no path for item {clicked_item:?}");
                        }
                    } else {
                        log::warn!("no item for click index {click_i:?}");
                    }
                }
            }
            Message::HighlightDeactivate(i) => {
                if let Some(item) = self.items_opt.as_mut().and_then(|f| f.get_mut(i)) {
                    item.state.highlighted = false;
                }
            }
            Message::HighlightActivate(i) => {
                if let Some(item) = self.items_opt.as_mut().and_then(|f| f.get_mut(i)) {
                    item.state.highlighted = true;
                }
            }
            Message::Resize(viewport) => {
                // Scroll to ensure focused item still in view
                if self.viewport_opt.map(|v| v.size()) != Some(viewport.size())
                    && let Some(offset) = self.select_focus_scroll()
                {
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

                self.viewport_opt = Some(viewport);
            }
            Message::Scroll(viewport) => {
                self.scroll_opt = Some(viewport.absolute_offset());
            }
            Message::ScrollTab(scroll_speed) => {
                commands.push(Command::Iced(
                    scrollable::scroll_by(
                        self.scrollable_id.clone(),
                        AbsoluteOffset {
                            x: 0.0,
                            y: scroll_speed,
                        },
                    )
                    .into(),
                ));
            }
            Message::ScrollToFocused => {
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
            }
            Message::SearchContext(location, context) => {
                if location == self.location {
                    self.search_context = context.0;
                } else {
                    log::warn!(
                        "search context provided for {:?} instead of {:?}",
                        location,
                        self.location
                    );
                }
            }
            Message::SearchOutcome(location, outcome) => {
                if location == self.location {
                    self.search_outcome = outcome;
                }
            }
            Message::SearchReady(finished) => {
                self.take_search_results(finished, MAX_SEARCH_LATENCY)
            }
            Message::SearchStop => {
                if self.search_context.is_some() {
                    // Results already sent are shown; dropping the search's
                    // subscription stops its reading.
                    self.take_search_results(true, MAX_SEARCH_LATENCY);
                    self.search_stopped = true;
                }
            }
            Message::SelectAll => {
                self.select_all();
                if self.select_focus.take().is_some() {
                    // Unfocus currently focused button
                    commands.push(Command::Iced(
                        widget::button::focus(widget::Id::unique()).into(),
                    ));
                }
            }
            Message::SelectFirst if self.group_by() != GroupBy::None => {
                commands.append(&mut self.navigate_groups(Motion::First, mod_shift));
            }
            Message::SelectLast if self.group_by() != GroupBy::None => {
                commands.append(&mut self.navigate_groups(Motion::Last, mod_shift));
            }
            Message::SelectFirst => {
                if self.select_position(0, 0, mod_shift) {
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
                    }
                }
            }
            Message::SelectLast => {
                if let Some(ref items) = self.items_opt
                    && let Some(last_pos) = items
                        .iter()
                        .filter_map(|item| item.state.pos_opt.get())
                        .max()
                    && self.select_position(last_pos.0, last_pos.1, mod_shift)
                {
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
                    }
                }
            }
            Message::SetOpenWith(mime, id) => {
                commands.push(Command::SetOpenWith(mime, id));
            }
            Message::SetPermissions(path, mode) => {
                commands.push(Command::SetPermissions(path, mode));
            }
            Message::ShiftPermissions(path_mode_opt, shift, bits) => match path_mode_opt {
                Some((path, mode)) => commands.push(Command::SetPermissions(
                    path,
                    set_mode_part(mode, shift, bits),
                )),
                // Shift permissions on all selected items
                None => {
                    let mut permissions = Vec::new();
                    for item in self.items_opt().map_or(Vec::new(), |items| {
                        items.iter().filter(|item| item.state.selected).collect()
                    }) {
                        if let (Some(path), Some(mode)) = (
                            item.path_opt(),
                            item.file_metadata().map(|metadata| metadata.mode()),
                        ) {
                            permissions.push((path.clone(), set_mode_part(mode, shift, bits)));
                        }
                    }
                    commands.push(Command::SetMultiplePermissions(permissions));
                }
            },
            Message::SetGroupBy(group_by) => {
                if self.groups_offered() {
                    self.group_by_opt = Some(group_by);
                    self.reset_groups();
                    let _ = self.arrange_list();
                    commands.push(Command::SetGroupBy(
                        self.location.normalize().to_string(),
                        group_by,
                    ));
                    commands.append(&mut self.update(Message::ScrollToFocused, modifiers));
                }
            }
            Message::ToggleGroup(key) => {
                self.edit_location = None;
                self.focused_group = None;
                self.clicked = None;
                self.selected_clicked = false;
                let had_focus = self.select_focus.is_some();
                self.toggle_group(key);
                if had_focus && self.select_focus.is_none() {
                    // Unfocus the button of the item now hidden
                    commands.push(Command::Iced(
                        widget::button::focus(widget::Id::unique()).into(),
                    ));
                }
            }
            Message::SetSort(heading_option, dir) => {
                if !matches!(self.location, Location::Search(..)) {
                    self.sort_name = heading_option;
                    self.sort_direction = dir;
                    if !matches!(self.location, Location::Desktop(..)) {
                        commands.push(Command::SetSort(
                            self.location.normalize().to_string(),
                            heading_option,
                            self.sort_direction,
                        ));
                    }
                }
            }
            Message::TabComplete(path, completions) => {
                if let Some(edit_location) = &mut self.edit_location
                    && edit_location.location.path_opt() == Some(&path)
                {
                    edit_location.completions = Some(completions);
                    commands.push(Command::Iced(
                        widget::text_input::focus(self.edit_location_id.clone()).into(),
                    ));
                }
            }
            Message::Thumbnail(path, thumbnail) => {
                if let Some(ref mut items) = self.items_opt {
                    let location = Location::Path(path);
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            let handle_opt = match &thumbnail {
                                ItemThumbnail::NotImage => None,
                                ItemThumbnail::Image(handle, _) => Some(widget::icon::Handle::new(
                                    false,
                                    widget::icon::Data::Image(handle.clone()),
                                )),
                                ItemThumbnail::Svg(handle) => Some(widget::icon::Handle::new(
                                    false,
                                    widget::icon::Data::Svg(handle.clone()),
                                )),
                                ItemThumbnail::Text(_text) => None,
                            };
                            if let Some(handle) = handle_opt {
                                item.icon_handle_grid.clone_from(&handle);
                                item.icon_handle_list.clone_from(&handle);
                                item.icon_handle_list_condensed = handle;
                            }
                            item.thumbnail_opt = Some(thumbnail);
                            break;
                        }
                    }
                }
            }
            Message::ImageDecoded(path, width, height, pixels, display_size, generation) => {
                let handle = widget::image::Handle::from_rgba(width, height, pixels);

                // Store decoded image handle if generation still matches (not superseded)
                self.large_image_manager.store_decoded_with_generation(
                    path,
                    handle,
                    display_size,
                    generation,
                );
            }
            Message::ToggleSort(heading_option) => {
                if !matches!(self.location, Location::Search(..)) {
                    let (sort_name, sort_direction, _) = self.sort_options();
                    let heading_sort = if sort_name == heading_option {
                        !sort_direction
                    } else {
                        // Default times to newest first, and others to ascending.
                        !matches!(
                            heading_option,
                            HeadingOptions::Modified | HeadingOptions::Created
                        )
                    };

                    if !matches!(self.location, Location::Desktop(..)) {
                        commands.push(Command::SetSort(
                            self.location.normalize().to_string(),
                            heading_option,
                            heading_sort,
                        ));
                    }

                    self.sort_direction = heading_sort;
                    self.sort_name = heading_option;
                }
            }
            Message::ResizeColumn(column, width) => {
                if self.columns_customizable() {
                    self.list_columns()
                        .resize(&mut self.config.columns, column, width);
                }
            }
            Message::ResizeColumnEnd => {
                commands.push(Command::SetColumns(self.config.columns));
            }
            Message::ResetColumn(column) => {
                if self.columns_customizable() {
                    self.config.columns.reset_width(column);
                    commands.push(Command::SetColumns(self.config.columns));
                }
            }
            Message::Drop(Some((to, mut from))) => {
                self.dnd_hovered = None;
                // The compositor ignores the keys, and keeps the action chosen when the
                // pointer entered the folder: the keys held at the drop decide.
                if let Some(action) = drop_action(modifiers) {
                    from.kind = drop_kind(action, true);
                }
                match to {
                    Location::Desktop(to, ..)
                    | Location::Path(to)
                    | Location::Network(_, _, Some(to)) => {
                        // A move of an overlapping selection is passed on whole, to be refused.
                        let overlapping = matches!(from.kind, ClipboardKind::Cut { is_dnd }
                            if crate::operation::overlapping_move(&from.paths, &to, is_dnd).is_some());
                        if !overlapping && let Ok(entries) = fs::read_dir(&to) {
                            for i in entries.into_iter().filter_map(Result::ok) {
                                let i = i.path();
                                from.paths.retain(|p| &i != p);
                                if from.paths.is_empty() {
                                    log::info!("All dropped files already in target directory.");
                                    return commands;
                                }
                            }
                        }
                        commands.push(Command::DropFiles(to, from));
                    }
                    Location::Trash if matches!(from.kind, ClipboardKind::Cut { .. }) => {
                        commands.push(Command::Delete(from.paths));
                    }
                    _ => {
                        log::warn!("{:?} to {:?} is not supported.", from.kind, to);
                    }
                }
            }
            Message::Drop(None) => {
                self.dnd_hovered = None;
            }
            Message::DndHover(loc) => {
                if self
                    .dnd_hovered
                    .as_ref()
                    .is_some_and(|(l, i)| *l == loc && i.elapsed() > HOVER_DURATION)
                {
                    cd = Some(loc);
                }
            }
            Message::DndEnter(loc) => {
                self.dnd_hovered = Some((loc.clone(), Instant::now()));
                if loc != self.location {
                    commands.push(Command::Iced(
                        cosmic::Task::future(async move {
                            tokio::time::sleep(HOVER_DURATION).await;
                            Message::DndHover(loc)
                        })
                        .into(),
                    ));
                }
            }
            Message::DndLeave(loc) => {
                if Some(&loc) == self.dnd_hovered.as_ref().map(|(l, _)| l) {
                    self.dnd_hovered = None;
                }
            }
            Message::WindowDrag => {
                commands.push(Command::WindowDrag);
            }
            Message::WindowToggleMaximize => {
                commands.push(Command::WindowToggleMaximize);
            }
            Message::ZoomIn => {
                commands.push(Command::Action(Action::ZoomIn));
            }
            Message::ZoomOut => {
                commands.push(Command::Action(Action::ZoomOut));
            }
            Message::CalculateDirSizes(paths) => {
                self.calculate_dir_sizes(paths);
            }
            Message::DirectorySize(id, size) => {
                self.update_dir_size(id, size);
            }
            Message::DirectorySizeProgress(id, progress) => {
                self.update_dir_size(id, DirSize::Calculating(id, progress));
            }
            Message::CalculateSelectedFolderSizes => {
                self.calculate_folder_sizes(true);
            }
            Message::CalculateAllFolderSizes => {
                self.calculate_folder_sizes(false);
            }
            Message::StopFolderSizes => {
                self.folder_sizes.get_mut().stop_counting();
            }
            Message::FolderSizeProgress(id, progress) => {
                self.folder_sizes.get_mut().progress(id, progress);
            }
            Message::FolderSizeCounted(id, size) => {
                self.folder_sizes.get_mut().counted(id, size);
            }
            Message::UserName(uid, name) => {
                self.user_names.insert(uid, name);
            }
            #[cfg(feature = "gvfs")]
            Message::DirectoryChildren(path, children) => {
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.path_opt() == Some(&path) {
                            if let ItemMetadata::GvfsPath { children_opt, .. } = &mut item.metadata
                            {
                                *children_opt = Some(children);
                            }
                            break;
                        }
                    }
                }
            }
            Message::Checksums(path, checksum_state) => {
                let location = Location::Path(path);
                if let Some(ref mut item) = self.parent_item_opt
                    && item.location_opt.as_ref() == Some(&location)
                {
                    item.state.checksums = checksum_state.clone();
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            item.state.checksums = checksum_state;
                            break;
                        }
                    }
                }
            }
            Message::CalculateChecksums(path) => {
                let location = Location::Path(path.clone());
                if let Some(ref mut item) = self.parent_item_opt
                    && item.location_opt.as_ref() == Some(&location)
                {
                    item.state.checksums = ChecksumState::Calculating;
                }
                if let Some(ref mut items) = self.items_opt {
                    for item in items.iter_mut() {
                        if item.location_opt.as_ref() == Some(&location) {
                            item.state.checksums = ChecksumState::Calculating;
                            break;
                        }
                    }
                }
                commands.push(Command::Iced(
                    cosmic::Task::future(async move {
                        match calculate_checksums(&path).await {
                            Ok(checksums) => {
                                Message::Checksums(path, ChecksumState::Calculated(checksums))
                            }
                            Err(err) => Message::Checksums(path, ChecksumState::Error(err)),
                        }
                    })
                    .into(),
                ));
            }
            Message::CopyChecksum(value) => {
                commands.push(Command::Iced(cosmic::iced::clipboard::write(value).into()));
            }
        }

        // Scroll to top if needed
        if self.scroll_opt.is_none() {
            let offset = AbsoluteOffset { x: 0.0, y: 0.0 };
            self.scroll_opt = Some(offset);
            commands.push(Command::Iced(
                scrollable::scroll_to(
                    self.scrollable_id.clone(),
                    AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(0.0),
                    },
                )
                .into(),
            ));
        }

        // Change directory if requested
        if let Some(mut location) = cd {
            location = location.normalize();
            if matches!(self.mode, Mode::Desktop) {
                match location {
                    Location::Path(path) => {
                        commands.push(Command::OpenFile(vec![path]));
                    }
                    Location::Trash => {
                        commands.push(Command::OpenTrash);
                    }
                    _ => {}
                }
            } else {
                // Select parent if location is not directory
                let mut selected_paths = None;
                if let Some(path) = location.path_opt()
                    && !path.is_dir()
                    && let Some(parent) = path.parent()
                {
                    selected_paths = Some(vec![path.clone()]);
                    location = location.with_path(parent.to_path_buf());
                }
                if location != self.location || selected_paths.is_some() {
                    if location.path_opt().is_none_or(|path| path.is_dir()) {
                        if selected_paths.is_none() {
                            selected_paths =
                                self.location.path_opt().map(|path| vec![path.clone()]);
                        }
                        self.change_location(&location, history_i_opt);
                        commands.push(Command::ChangeLocation(
                            self.title(),
                            location,
                            selected_paths,
                        ));
                    } else {
                        log::warn!("tried to cd to {location:?} which is not a directory");
                    }
                }
            }
        }

        commands
    }

    pub(crate) fn sort_options(&self) -> (HeadingOptions, bool, bool) {
        match self.location {
            Location::Search(..) => (HeadingOptions::Modified, false, false),
            _ => {
                // A stored sort by a column that is not shown is not applied
                let (sort_name, sort_direction) = if self.can_sort_by(self.sort_name) {
                    (self.sort_name, self.sort_direction)
                } else {
                    (HeadingOptions::Name, true)
                };
                (sort_name, sort_direction, self.config.folders_first)
            }
        }
    }

    /// Whether the user chooses and resizes the columns here. Trash and Search have their own
    /// columns, and dialogs and the desktop keep the default ones.
    /// Whether items here live in other folders, so "Open item location" is offered.
    pub(crate) fn offers_item_location(&self) -> bool {
        self.location.is_recents() || matches!(self.location, Location::Search(..))
    }

    pub(crate) fn columns_customizable(&self) -> bool {
        matches!(self.mode, Mode::App)
            && !self.location.is_trash()
            && !matches!(self.location, Location::Search(..))
    }

    /// Whether sorting by `column` is offered: not for a column the user has hidden.
    pub(crate) fn can_sort_by(&self, column: HeadingOptions) -> bool {
        match column {
            HeadingOptions::Name | HeadingOptions::TrashedOn => true,
            HeadingOptions::Modified | HeadingOptions::Size => {
                // Icon view has no columns to hide
                self.location.is_trash()
                    || self.config.view != View::List
                    || self.config.columns.shows(column)
            }
            HeadingOptions::Type
            | HeadingOptions::Created
            | HeadingOptions::Owner
            | HeadingOptions::Permissions
            | HeadingOptions::Extension => {
                !self.location.is_trash() && self.config.columns.shows(column)
            }
        }
    }

    /// Owner of `item` as shown in the Owner column: a user without a known name is shown by
    /// number.
    fn owner_label<'a>(&'a self, item: &'a Item) -> Option<Cow<'a, str>> {
        Some(match item.metadata.owner()? {
            Owner::Uid(uid) => match self.user_names.get(&uid) {
                Some(Some(name)) => Cow::Borrowed(name.as_str()),
                _ => Cow::Owned(uid.to_string()),
            },
            Owner::Reported(owner) => Cow::Borrowed(owner),
        })
    }

    /// A listed owner whose name the Owner column still needs. They are looked up one at a time
    /// and in this order, as system and local users come before those of a directory service,
    /// which may be slow to answer.
    fn next_user_to_name(&self) -> Option<u32> {
        if !self.columns_customizable() || !self.config.columns.shows(HeadingOptions::Owner) {
            return None;
        }
        self.items_opt
            .iter()
            .flatten()
            .filter_map(|item| match item.metadata.owner()? {
                Owner::Uid(uid) => Some(uid),
                Owner::Reported(_) => None,
            })
            .filter(|uid| !self.user_names.contains_key(uid))
            .min()
    }

    /// Whether this view can count and show the total size of folders: it is a list
    /// with a Size column, of a folder on local storage.
    pub(crate) fn folder_sizes_offered(&self) -> bool {
        if !self.size_column_shown() {
            return false;
        }
        match &self.location {
            Location::Path(path) => self.folder_sizes.borrow_mut().countable(path),
            _ => false,
        }
    }

    fn size_column_shown(&self) -> bool {
        // The condensed layout shows sizes whichever columns are chosen
        matches!(self.mode, Mode::App)
            && self.config.view == View::List
            && (self.config.columns.shows(HeadingOptions::Size)
                || self
                    .size_opt
                    .get()
                    .is_some_and(|size| size.width < CONDENSED_WIDTH))
    }

    /// The path of `item` if it is a listed folder whose size is counted.
    fn countable_folder<'a>(&self, item: &'a Item) -> Option<&'a PathBuf> {
        let ItemMetadata::Path { metadata, .. } = &item.metadata else {
            return None;
        };
        if !metadata.is_dir() || (item.hidden && !self.config.show_hidden) {
            return None;
        }
        item.path_opt()
            .filter(|path| !self.folder_sizes.borrow().is_skipped(path))
    }

    /// The Size cell of a folder where [`Self::folder_sizes_offered`]; `None` for rows
    /// whose size was not asked for.
    fn folder_size_cell(&self, item: &Item) -> Option<SizeCell> {
        let path = self.countable_folder(item)?;
        self.folder_sizes.borrow().cell(path)
    }

    /// The folders that Calculate would count: all listed ones, on screen or not, or
    /// only the selected ones.
    fn folders_to_calculate(&self, selected_only: bool) -> impl Iterator<Item = (&Item, &PathBuf)> {
        let items = self
            .items_opt
            .as_ref()
            .filter(|_| self.folder_sizes_offered());
        items
            .into_iter()
            .flatten()
            .filter(move |item| item.state.selected || !selected_only)
            .filter_map(|item| Some((item, self.countable_folder(item)?)))
    }

    pub(crate) fn can_calculate_folder_sizes(&self, selected_only: bool) -> bool {
        self.folders_to_calculate(selected_only).next().is_some()
    }

    /// Whether folder sizes are being counted for the list.
    pub(crate) fn can_stop_folder_sizes(&self) -> bool {
        self.folder_sizes_offered() && self.folder_sizes.borrow().is_busy()
    }

    fn calculate_folder_sizes(&mut self, selected_only: bool) {
        let folders: Vec<_> = self
            .folders_to_calculate(selected_only)
            .map(|(item, path)| (path.clone(), item.metadata.modified()))
            .collect();
        let sizes = self.folder_sizes.get_mut();
        for (path, modified) in folders {
            sizes.request(&path, modified);
        }
    }

    /// Checks the folder sizes against the new items of the same location.
    fn relist_folder_sizes(&mut self) {
        let listed = self
            .items_opt
            .iter()
            .flatten()
            .filter(|item| item.metadata.is_dir())
            .filter_map(|item| Some((item.path_opt()?.as_path(), item.metadata.modified())))
            .collect();
        self.folder_sizes.get_mut().relist(&listed);
    }

    /// Starts the walks that were asked for, visible rows first, and cancels the
    /// ones whose folders are no longer shown.
    fn schedule_folder_sizes(&self) {
        if !self.folder_sizes.borrow().is_busy() {
            return;
        }
        if !self.folder_sizes_offered() {
            self.folder_sizes.borrow_mut().cancel();
            return;
        }
        let Some(items) = &self.items_opt else {
            return;
        };
        let folders: Vec<_> = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| Some((i, item, self.countable_folder(item)?)))
            .collect();
        let shown: FxHashSet<&Path> = folders.iter().map(|(_, _, path)| path.as_path()).collect();

        let mut pending = {
            let mut sizes = self.folder_sizes.borrow_mut();
            sizes.retain_walks(|path| shown.contains(path));
            if sizes.free_jobs() == 0 {
                return;
            }
            folders
                .into_iter()
                .filter(|(_, _, path)| sizes.is_queued(path))
                .collect::<Vec<_>>()
        };
        if pending.is_empty() {
            return;
        }

        let scroll_y = self.scroll_opt.map_or(0.0, |offset| offset.y);
        let height = self.size_opt.get().map_or(0.0, |size| size.height);
        // Rows get their place when first drawn; until then it follows from the order
        let mut order = vec![0; items.len()];
        if pending
            .iter()
            .any(|(_, item, _)| item.state.rect_opt.get().is_none())
        {
            for (row, (i, _)) in self.column_sort().into_iter().flatten().enumerate() {
                order[i] = row;
            }
        }
        let collapsed = self.collapsed_indices();
        pending.sort_by_cached_key(|&(i, item, _)| match item.state.rect_opt.get() {
            _ if collapsed.contains(&i) => (true, usize::MAX),
            Some(rect) => {
                let visible = rect.y + rect.height > scroll_y && rect.y < scroll_y + height;
                (!visible, rect.y as usize)
            }
            None => (false, order[i]),
        });

        let mut sizes = self.folder_sizes.borrow_mut();
        let free = sizes.free_jobs();
        for (_, _, path) in pending.into_iter().take(free) {
            sizes.start(path);
        }
    }

    /// The folder whose files get Git badges: an ordinary one shown in the main window.
    pub(crate) fn git_folder(&self) -> Option<&PathBuf> {
        match &self.location {
            Location::Path(path) if matches!(self.mode, Mode::App) => Some(path),
            _ => None,
        }
    }

    /// Takes the badges read for `folders`, ignoring those for a folder since left.
    pub(crate) fn set_git_badges(&mut self, folders: &[PathBuf], badges: &Arc<GitBadges>) {
        if self
            .git_folder()
            .is_some_and(|folder| folders.contains(folder))
        {
            self.git_badges = badges.clone();
        }
    }

    /// The badge of the file in this folder that `item` lists. Only its name counts: its
    /// path is the one the folder was opened with, which may lead through a link, while
    /// the location and the badges have the resolved one.
    pub(crate) fn git_badge(&self, item: &Item) -> Option<GitBadge> {
        let name = item.path_opt()?.file_name()?;
        self.git_badges.get(&self.git_folder()?.join(name)).copied()
    }

    /// The columns right of Name at the current view width.
    fn list_columns(&self) -> ListColumns {
        let cosmic_theme::Spacing {
            space_s, space_xxs, ..
        } = theme::spacing();

        let (config, mut shown) = if self.location.is_trash() {
            (
                ColumnConfig::DEFAULT,
                vec![HeadingOptions::TrashedOn, HeadingOptions::Size],
            )
        } else if matches!(self.location, Location::Search(..)) {
            (
                ColumnConfig::DEFAULT,
                vec![HeadingOptions::Modified, HeadingOptions::Size],
            )
        } else {
            (self.config.columns, OPTIONAL_COLUMNS.to_vec())
        };
        shown.retain(|&column| config.shows(column));

        ListColumns::with_size_floor(
            &config,
            &shown,
            self.size_opt.get().map_or(0.0, |size| size.width),
            f32::from(space_s + space_xxs),
            f32::from(space_xxs),
            if self.config.exact_sizes {
                EXACT_SIZE_WIDTH
            } else {
                MIN_COLUMN_WIDTH
            },
        )
    }

    /// Items in the order they are listed: by section when grouping, then by the sort column.
    pub(crate) fn column_sort(&self) -> Option<Vec<(usize, &Item)>> {
        if self.group_by() == GroupBy::None {
            return self.sorted_by_column();
        }
        let items = self.grouped_items()?;
        Some(items.into_iter().map(|(_, i, item)| (i, item)).collect())
    }

    fn sorted_by_column(&self) -> Option<Vec<(usize, &Item)>> {
        let check_reverse = |ord: Ordering, sort: bool| {
            if sort { ord } else { ord.reverse() }
        };
        let mut items: Vec<_> = self.items_opt.as_ref()?.iter().enumerate().collect();
        let (sort_name, sort_direction, folders_first) = self.sort_options();
        match sort_name {
            HeadingOptions::Size
                if self.folder_sizes_offered() && !self.folder_sizes.borrow().is_empty() =>
            {
                // Indexed by item position, which is the first member of each entry
                let keys: Vec<_> = items
                    .iter()
                    .map(|(_, item)| {
                        let is_dir = item.metadata.is_dir();
                        let bytes = if is_dir {
                            self.folder_size_cell(item).and_then(SizeCell::bytes)
                        } else {
                            item.metadata.file_size()
                        };
                        SizeKey { is_dir, bytes }
                    })
                    .collect();
                items.sort_by(|a, b| {
                    compare_sizes(keys[a.0], keys[b.0], sort_direction, folders_first)
                        .then_with(|| LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name))
                });
            }
            HeadingOptions::Size => {
                items.sort_by(|a, b| {
                    // entries take precedence over size
                    let get_size = |x: &Item| match &x.metadata {
                        ItemMetadata::Path {
                            metadata,
                            children_opt,
                        } => {
                            if metadata.is_dir() {
                                (true, children_opt.unwrap_or_default() as u64)
                            } else {
                                (false, metadata.len())
                            }
                        }
                        ItemMetadata::Trash { size, .. } => match size {
                            TrashItemSize::Entries(entries) => (true, *entries as u64),
                            TrashItemSize::Bytes(bytes) => (false, *bytes),
                        },
                        ItemMetadata::SimpleDir { entries } => (true, *entries),
                        ItemMetadata::SimpleFile { size } => (false, *size),
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath {
                            size_opt,
                            children_opt,
                            is_dir,
                            ..
                        } => {
                            if *is_dir {
                                (true, children_opt.unwrap_or_default() as u64)
                            } else {
                                (false, size_opt.unwrap_or_default())
                            }
                        }
                    };
                    let (a_is_entry, a_size) = get_size(a.1);
                    let (b_is_entry, b_size) = get_size(b.1);

                    match (a_is_entry, b_is_entry) {
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => check_reverse(a_size.cmp(&b_size), sort_direction),
                    }
                });
            }
            HeadingOptions::Name => items.sort_by(|a, b| {
                if folders_first {
                    match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => check_reverse(
                            LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name),
                            sort_direction,
                        ),
                    }
                } else {
                    check_reverse(
                        LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name),
                        sort_direction,
                    )
                }
            }),
            HeadingOptions::Modified => {
                items.sort_by(|a, b| {
                    let a_modified = a.1.metadata.modified();
                    let b_modified = b.1.metadata.modified();
                    if folders_first {
                        match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            _ => check_reverse(a_modified.cmp(&b_modified), sort_direction),
                        }
                    } else {
                        check_reverse(a_modified.cmp(&b_modified), sort_direction)
                    }
                });
            }
            HeadingOptions::TrashedOn => {
                let time_deleted = |x: &Item| match &x.metadata {
                    ItemMetadata::Trash { entry, .. } => entry.time_deleted,
                    _ => None,
                };

                items.sort_by(|a, b| {
                    let a_time_deleted = time_deleted(a.1);
                    let b_time_deleted = time_deleted(b.1);
                    if folders_first {
                        match (a.1.metadata.is_dir(), b.1.metadata.is_dir()) {
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            _ => check_reverse(a_time_deleted.cmp(&b_time_deleted), sort_direction),
                        }
                    } else {
                        check_reverse(b_time_deleted.cmp(&a_time_deleted), sort_direction)
                    }
                });
            }
            HeadingOptions::Type => {
                // Indexed by item position, which is the first member of each entry
                let labels: Vec<_> = items.iter().map(|(_, item)| item.type_label()).collect();
                items.sort_by(|a, b| {
                    compare_folders(a.1, b.1, folders_first)
                        .then_with(|| {
                            check_reverse(
                                LANGUAGE_SORTER.compare(&labels[a.0], &labels[b.0]),
                                sort_direction,
                            )
                        })
                        .then_with(|| LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name))
                });
            }
            HeadingOptions::Created => items.sort_by(|a, b| {
                compare_folders(a.1, b.1, folders_first)
                    .then_with(|| {
                        compare_known(
                            a.1.metadata.created(),
                            b.1.metadata.created(),
                            sort_direction,
                            Ord::cmp,
                        )
                    })
                    .then_with(|| LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name))
            }),
            HeadingOptions::Owner | HeadingOptions::Extension => {
                // Indexed by item position, which is the first member of each entry
                let labels: Vec<_> = items
                    .iter()
                    .map(|(_, item)| match sort_name {
                        HeadingOptions::Owner => self.owner_label(item),
                        _ => item.extension().map(Cow::Borrowed),
                    })
                    .collect();
                items.sort_by(|a, b| {
                    compare_folders(a.1, b.1, folders_first)
                        .then_with(|| {
                            compare_known(
                                labels[a.0].as_deref(),
                                labels[b.0].as_deref(),
                                sort_direction,
                                |a, b| LANGUAGE_SORTER.compare(a, b),
                            )
                        })
                        .then_with(|| LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name))
                });
            }
            HeadingOptions::Permissions => items.sort_by(|a, b| {
                compare_folders(a.1, b.1, folders_first)
                    .then_with(|| {
                        compare_known(
                            a.1.metadata.permissions(),
                            b.1.metadata.permissions(),
                            sort_direction,
                            Ord::cmp,
                        )
                    })
                    .then_with(|| LANGUAGE_SORTER.compare(&a.1.display_name, &b.1.display_name))
            }),
        }
        Some(items)
    }

    fn dnd_dest<'a>(
        &self,
        location: &Location,
        element: impl Into<Element<'a, Message>>,
        modifiers: Modifiers,
    ) -> Element<'a, Message> {
        let is_dnd_hovered = self.dnd_hovered.as_ref().map(|(l, _)| l) == Some(location);
        let mut container = widget::container(drop_target(location, element, modifiers));
        // Desktop will not show DnD indicator
        if is_dnd_hovered && !matches!(self.mode, Mode::Desktop) {
            container = container.style(|t| {
                let mut a = widget::container::Style::default();
                let t = t.cosmic();
                let mut bg = t.accent_color();
                bg.alpha = 0.2;
                a.background = Some(Color::from(bg).into());
                a.border = Border {
                    color: t.accent_color().into(),
                    width: 1.0,
                    radius: t.radius_s().into(),
                };
                a
            });
        }
        container.into()
    }

    pub fn gallery_view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxs,
            space_xs,
            space_m,
            ..
        } = theme::spacing();

        let mut name_opt = None;
        let mut element_opt: Option<Element<Message>> = None;
        if let Some(index) = self.select_focus
            && let Some(items) = &self.items_opt
            && let Some(item) = items.get(index)
        {
            name_opt = Some(widget::text::heading(&item.display_name));
            match item
                .thumbnail_opt
                .as_ref()
                .unwrap_or(&ItemThumbnail::NotImage)
            {
                ItemThumbnail::NotImage => {}
                ItemThumbnail::Image(handle, original_dims) => {
                    // Determine which image to show based on async decode state
                    let mut is_loading = false;
                    let mut error_msg_opt = None;
                    let image_handle = if let Some(path) = item.path_opt() {
                        if let Some(error_msg) = self.large_image_manager.get_error(path) {
                            error_msg_opt = Some(error_msg.clone());
                            handle.clone()
                        } else if self.large_image_manager.is_decoding(path) {
                            // Currently decoding (initial or re-decode) --> show cached/thumbnail with loading indicator
                            is_loading = true;
                            // Use decoded handle if available (re-decode), otherwise thumbnail (initial decode)
                            self.large_image_manager
                                .get_decoded(path)
                                .cloned()
                                .unwrap_or_else(|| handle.clone())
                        } else if let Some(decoded_handle) =
                            self.large_image_manager.get_decoded(path)
                        {
                            // Decoded and not currently decoding --> use it
                            decoded_handle.clone()
                        } else if let Some((w, h)) = original_dims {
                            // Check if image needs tiling
                            if should_use_tiling(*w, *h) {
                                // Large image --> show thumbnail only
                                handle.clone()
                            } else {
                                // Normal-sized image --> load full resolution directly
                                widget::image::Handle::from_path(path)
                            }
                        } else {
                            // No dimensions available --> show thumbnail
                            handle.clone()
                        }
                    } else {
                        handle.clone()
                    };

                    let content: cosmic::Element<'_, Message> =
                        if let Some(error_msg) = error_msg_opt {
                            widget::column::with_capacity(2)
                                .push(widget::image(image_handle))
                                .push(widget::text(format!("⚠ {}", error_msg)).size(13))
                                .padding(space_xs)
                                .align_x(cosmic::iced::Alignment::Center)
                                .into()
                        } else if is_loading {
                            widget::column::with_capacity(2)
                                .push(widget::image(image_handle))
                                .push(widget::text("Loading higher resolution...").size(14))
                                .padding(space_xs)
                                .align_x(cosmic::iced::Alignment::Center)
                                .into()
                        } else {
                            crate::load_image::loaded_image(image_handle).into()
                        };

                    element_opt = Some(widget::container(content).center(Length::Fill).into());
                }
                ItemThumbnail::Svg(handle) => {
                    element_opt = Some(
                        widget::svg(handle.clone())
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .into(),
                    );
                }
                ItemThumbnail::Text(text) => {
                    element_opt = Some(
                        widget::container(
                            widget::text_editor::text_editor(text)
                                .padding(space_xxs)
                                .style(text_editor_class),
                        )
                        .center(Length::Fill)
                        .into(),
                    );
                }
            }
        }

        let mut column = widget::column::with_capacity(2);
        column = column.push(widget::space::vertical().height(Length::Fixed(space_m.into())));
        {
            let mut row = widget::row::with_capacity(5).align_y(Alignment::Center);
            row = row.push(widget::space::horizontal());
            if let Some(name) = name_opt {
                row = row.push(name);
            }
            row = row.push(widget::space::horizontal());
            row = row.push(
                widget::button::icon(widget::icon::from_name("window-close-symbolic"))
                    .class(theme::Button::Standard)
                    .on_press(Message::Gallery(false)),
            );
            row = row.push(widget::space::horizontal().width(Length::Fixed(space_m.into())));
            // This mouse area provides window drag while the header bar is hidden
            let mouse_area = mouse_area::MouseArea::new(row)
                .on_press(|_| Message::WindowDrag)
                .on_double_click(|_| Message::WindowToggleMaximize);
            column = column.push(mouse_area);
        }
        {
            let mut row = widget::row::with_capacity(7).align_y(Alignment::Center);
            row = row.push(widget::space::horizontal().width(Length::Fixed(space_m.into())));
            row = row.push(
                widget::button::icon(widget::icon::from_name("go-previous-symbolic"))
                    .padding(space_xs)
                    .class(theme::Button::Standard)
                    .on_press(Message::GalleryPrevious),
            );
            row = row.push(widget::space::horizontal().width(Length::Fixed(space_xxs.into())));
            if let Some(element) = element_opt {
                row = row.push(element);
            } else {
                row = row.push(space::horizontal().width(Length::Fill));
                row = row.push(space::vertical().height(Length::Fill));
            }
            row = row.push(widget::space::horizontal().width(Length::Fixed(space_xxs.into())));
            row = row.push(
                widget::button::icon(widget::icon::from_name("go-next-symbolic"))
                    .padding(space_xs)
                    .class(theme::Button::Standard)
                    .on_press(Message::GalleryNext),
            );
            row = row.push(widget::space::horizontal().width(Length::Fixed(space_m.into())));
            column = column.push(row);
        }

        widget::container(column)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|theme| {
                let cosmic = theme.cosmic();
                let mut bg = cosmic.bg_color();
                bg.alpha = 0.75;
                widget::container::Style {
                    background: Some(Color::from(bg).into()),
                    ..Default::default()
                }
            })
            .into()
    }

    pub fn location_view(&self, modifiers: Modifiers) -> Element<'_, Message> {
        //TODO: responsiveness is done in a hacky way, potentially move this to a custom widget?
        fn text_width<'a>(
            content: &'a str,
            font: font::Font,
            font_size: f32,
            line_height: f32,
        ) -> f32 {
            let text: text::Text<&'a str, font::Font> = text::Text {
                content,
                bounds: Size::INFINITE,
                size: font_size.into(),
                line_height: text::LineHeight::Absolute(line_height.into()),
                font,
                align_x: text::Alignment::Left,
                align_y: Vertical::Top,
                shaping: text::Shaping::default(),
                wrapping: text::Wrapping::None,
                ellipsize: text::Ellipsize::End(text::EllipsizeHeightLimit::Lines(1)),
            };
            graphics::text::Paragraph::with_text(text)
                .min_bounds()
                .width
        }
        fn text_width_body(content: &str) -> f32 {
            text_width(content, font::default(), 14.0, 20.0)
        }
        fn text_width_heading(content: &str) -> f32 {
            text_width(content, font::semibold(), 14.0, 20.0)
        }

        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_s,
            space_m,
            ..
        } = theme::spacing();

        let size = self.size_opt.get().unwrap_or(Size::new(0.0, 0.0));

        let mut row = widget::row::with_capacity(5)
            .align_y(Alignment::Center)
            .padding([space_xxxs, 0]);
        let mut w = 0.0;

        let mut prev_button =
            widget::button::custom(widget::icon::from_name("go-previous-symbolic").size(16))
                .padding(space_xxs)
                .class(theme::Button::Icon);
        if self.history_i > 0 && !self.history.is_empty() {
            prev_button = prev_button.on_press(Message::GoPrevious);
        }
        row = row.push(prev_button);
        w += f32::from(space_xxs).mul_add(2.0, 16.0);

        let mut next_button =
            widget::button::custom(widget::icon::from_name("go-next-symbolic").size(16))
                .padding(space_xxs)
                .class(theme::Button::Icon);
        if self.history_i + 1 < self.history.len() {
            next_button = next_button.on_press(Message::GoNext);
        }
        row = row.push(next_button);
        w += f32::from(space_xxs).mul_add(2.0, 16.0);

        row = row.push(widget::space::horizontal().width(Length::Fixed(space_s.into())));
        w += f32::from(space_s);

        let condensed = size.width < CONDENSED_WIDTH;

        let (sort_name, sort_direction, _) = self.sort_options();
        let heading_item = |column: HeadingOptions, width| -> Element<'_, Message> {
            let mut row = widget::row::with_capacity(2)
                .align_y(Alignment::Center)
                .spacing(space_xxxs)
                .width(width);
            row = row.push(
                widget::text::heading(column.to_string())
                    .wrapping(text::Wrapping::None)
                    .ellipsize(text::Ellipsize::End(text::EllipsizeHeightLimit::Lines(1))),
            );
            match (sort_name == column, sort_direction) {
                (true, true) => {
                    row = row.push(widget::icon::from_name("pan-down-symbolic").size(16));
                }
                (true, false) => {
                    row = row.push(widget::icon::from_name("pan-up-symbolic").size(16));
                }
                _ => {}
            }
            mouse_area::MouseArea::new(row)
                .on_press(move |_point_opt| Message::ToggleSort(column))
                .into()
        };

        let list_columns = self.list_columns();
        let header_widths: Vec<_> = list_columns.header_widths(space_xxs.into()).collect();
        let mut heading_cells = vec![heading_item(HeadingOptions::Name, Length::Fill)];
        heading_cells.extend(
            header_widths
                .iter()
                .map(|&(column, width)| heading_item(column, Length::Fixed(width))),
        );
        let heading_row = widget::row::with_children(heading_cells)
            .align_y(Alignment::Center)
            .height(Length::Fixed((space_m + 4).into()))
            .padding([0, space_xxs]);

        let heading_row: Element<'_, Message> = if self.columns_customizable() {
            // Not `header_widths`: a drag changes the width of the column itself
            let header = ResizableHeader::new(
                heading_row,
                list_columns.columns,
                Message::ResizeColumn,
                Message::ResizeColumnEnd,
                Message::ResetColumn,
            );
            let mut context_menu = widget::context_menu(
                header,
                Some(menu::column_context_menu(&self.config.columns)),
            )
            .on_surface_action(Message::Surface);
            if let Some(window_id) = self.window_id {
                context_menu = context_menu.window_id(window_id);
            }
            context_menu.into()
        } else {
            heading_row.into()
        };

        let accent_rule =
            rule::horizontal(1).class(theme::Rule::Custom(Box::new(|theme| rule::Style {
                color: theme.cosmic().accent_color().into(),
                radius: 0.0.into(),
                fill_mode: rule::FillMode::Full,
                snap: true,
            })));
        let heading_rule = widget::container(rule::horizontal(1))
            .padding([0, theme::active().cosmic().corner_radii.radius_xs[0] as u16]);

        if let Some(edit_location) = &self.edit_location {
            let mut text_input = None;

            if let Location::Network(ref uri, ..) = edit_location.location {
                let location = edit_location.location.clone();
                text_input = Some(
                    widget::text_input("", uri.clone())
                        .id(self.edit_location_id.clone())
                        .on_input(move |input| {
                            Message::EditLocation(Some(location.with_uri(input).into()))
                        })
                        .on_submit(|_| Message::EditLocationSubmit)
                        .line_height(1.0),
                );
            } else if let Some(resolved_location) = edit_location.resolve()
                && let Some(path) = resolved_location.path_opt().cloned()
            {
                text_input = Some(
                    widget::text_input("", path.to_string_lossy().into_owned())
                        .id(self.edit_location_id.clone())
                        .on_input(move |input| {
                            Message::EditLocation(Some(
                                resolved_location.with_path(PathBuf::from(input)).into(),
                            ))
                        })
                        .on_submit(|_| Message::EditLocationSubmit)
                        .on_tab(Message::EditLocationTab)
                        .on_unfocus(Message::EditLocation(None))
                        .line_height(1.0),
                );
            }
            if let Some(text_input) = text_input {
                row = row.push(
                    widget::button::custom(
                        widget::icon::from_name("window-close-symbolic").size(16),
                    )
                    .on_press(Message::EditLocation(None))
                    .padding(space_xxs)
                    .class(theme::Button::Icon),
                );
                let mut popover =
                    widget::popover(text_input).position(widget::popover::Position::Bottom);
                if let Some(completions) = &edit_location.completions
                    && !completions.is_empty()
                {
                    let mut column =
                        widget::column::with_capacity(completions.len()).padding(space_xxs);
                    for (i, (name, _path)) in completions.iter().enumerate() {
                        let selected = edit_location.selected == Some(i);
                        column = column.push(
                            widget::button::custom(widget::text::body(name))
                                .class(if selected {
                                    theme::Button::Standard
                                } else {
                                    theme::Button::HeaderBar
                                })
                                .on_press(Message::EditLocationComplete(i))
                                .padding(space_xxs)
                                .width(Length::Fill),
                        );
                    }
                    popover = popover.popup(
                        widget::container(column)
                            .class(theme::Container::Dropdown)
                            //TODO: This is a hack to get the popover to be the right width
                            .max_width(size.width - 140.0),
                    );
                }
                row = row.push(popover);
                let mut column = widget::column::with_capacity(4).padding([0, space_s]);
                column = column.push(row);
                column = column.push(accent_rule);
                if self.config.view == View::List && !condensed {
                    column = column.push(heading_row);
                    column = column.push(heading_rule);
                }
                return column.into();
            }
        } else if let Some(path) = self.location.path_opt() {
            row = row.push(
                crate::mouse_area::MouseArea::new(
                    widget::button::custom(widget::icon::from_name("edit-symbolic").size(16))
                        .padding(space_xxs)
                        .class(theme::Button::Icon)
                        .on_press(Message::EditLocation(Some(self.location.clone().into()))),
                )
                .on_middle_press(move |_| Message::OpenInNewTab(path.clone())),
            );
            w += f32::from(space_xxs).mul_add(2.0, 16.0);
        }

        let mut children: Vec<Element<_>> = Vec::new();
        match &self.location {
            Location::Desktop(path, ..)
            | Location::Path(path)
            | Location::Search(SearchLocation::Path(path), ..) => {
                let excess_str = "...";
                let excess_width = text_width_body(excess_str);
                for (index, ancestor) in path.ancestors().enumerate() {
                    let (name, found_home) = folder_name(ancestor);
                    let (name_width, name_text) = if children.is_empty() {
                        (
                            text_width_heading(&name),
                            widget::text::heading(name)
                                .wrapping(text::Wrapping::None)
                                .ellipsize(text::Ellipsize::End(
                                    text::EllipsizeHeightLimit::Lines(1),
                                )),
                        )
                    } else {
                        children.push(
                            widget::icon::from_name("go-next-symbolic")
                                .size(16)
                                .icon()
                                .into(),
                        );
                        w += 16.0;
                        (
                            text_width_body(&name),
                            widget::text::body(name).wrapping(text::Wrapping::None),
                        )
                    };

                    // Add padding for mouse area
                    w += 2.0 * f32::from(space_xxxs);

                    let mut row = widget::row::with_capacity(2)
                        .align_y(Alignment::Center)
                        .spacing(space_xxxs);
                    //TODO: figure out why this hardcoded offset is needed after the first item is ellipsed
                    let overflow_offset = 64.0;
                    let overflow = w + name_width + overflow_offset > size.width && index > 0;
                    if overflow {
                        row = row.push(widget::text::body(excess_str));
                        w += excess_width;
                    } else {
                        row = row.push(name_text);
                        w += name_width;
                    }

                    let location = self.location.with_path(ancestor.to_path_buf());
                    let mouse_area = crate::mouse_area::MouseArea::new(
                        widget::button::custom(row)
                            .padding(space_xxxs)
                            .class(if self.location_context_menu_index == Some(index) {
                                theme::Button::LinkActive
                            } else {
                                theme::Button::Link
                            })
                            .on_press(if ancestor == path {
                                Message::EditLocation(Some(self.location.clone().into()))
                            } else {
                                Message::Location(location.clone())
                            }),
                    );

                    let mouse_area = if let Location::Path(_) = &self.location {
                        mouse_area
                            .on_middle_press(move |_| Message::OpenInNewTab(ancestor.to_path_buf()))
                    } else {
                        mouse_area
                    };

                    // Each breadcrumb carries the menu for its own ancestor index
                    let mut context_menu =
                        widget::context_menu(mouse_area, Some(menu::location_context_menu(index)))
                            .on_open(Message::LocationContextMenuIndex(Some(index)))
                            .on_close(Message::LocationContextMenuIndex(None))
                            .on_surface_action(Message::Surface);
                    if let Some(window_id) = self.window_id {
                        context_menu = context_menu.window_id(window_id);
                    }
                    children.push(self.dnd_dest(&location, context_menu, modifiers));

                    if found_home || overflow {
                        break;
                    }
                }
                children.reverse();
            }
            Location::Trash | Location::Search(SearchLocation::Trash, ..) => {
                children.push(
                    widget::button::custom(widget::text::heading(fl!("trash")))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Trash))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
            Location::Recents | Location::Search(SearchLocation::Recents, ..) => {
                children.push(
                    widget::button::custom(widget::text::heading(fl!("recents")))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Recents))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
            Location::Network(uri, display_name, path) => {
                children.push(
                    widget::button::custom(widget::text::heading(display_name))
                        .padding(space_xxxs)
                        .on_press(Message::Location(Location::Network(
                            uri.clone(),
                            display_name.clone(),
                            path.clone(),
                        )))
                        .class(theme::Button::Text)
                        .into(),
                );
            }
        }

        row = row.extend(children);
        let mut column = widget::column::with_capacity(4).padding([0, space_s]);
        column = column.push(row);
        column = column.push(accent_rule);

        if self.config.view == View::List && !condensed {
            column = column.push(heading_row);
            column = column.push(heading_rule);
        }

        column.into()
    }

    pub fn empty_view(&self, has_hidden: bool) -> Element<'_, Message> {
        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        mouse_area::MouseArea::new(widget::column::with_children([widget::container(
            match self.mode {
                Mode::App | Mode::Dialog(_) => widget::column::with_children([
                    widget::icon::from_name("folder-symbolic")
                        .size(64)
                        .icon()
                        .into(),
                    widget::text::body(if has_hidden {
                        fl!("empty-folder-hidden")
                    } else if matches!(self.location, Location::Search(..)) {
                        fl!("no-results")
                    } else {
                        fl!("empty-folder")
                    })
                    .into(),
                ]),
                Mode::Desktop => widget::column::with_capacity(0),
            }
            .align_x(Alignment::Center)
            .spacing(space_xxs),
        )
        .center(Length::Fill)
        .into()]))
        .on_press(|_| Message::Click(None))
        .into()
    }

    pub fn grid_view(
        &self,
        modifiers: Modifiers,
        differences: Option<&[Difference]>,
    ) -> (
        Option<Element<'static, Message>>,
        Element<'_, Message>,
        bool,
    ) {
        let cosmic_theme::Spacing {
            space_xxs,
            space_xxxs,
            ..
        } = theme::spacing();

        let TabConfig {
            show_hidden,
            mut icon_sizes,
            ..
        } = self.config;

        let mut grid_spacing = space_xxs;
        if let Location::Desktop(_path, _output, desktop_config) = &self.location {
            icon_sizes.grid = desktop_config.icon_size;
            grid_spacing = desktop_config.grid_spacing_for(space_xxs);
        }

        let text_height = 3 * 20; // 3 lines of text
        let item_width = (3 * space_xxs + icon_sizes.grid() + 3 * space_xxs) as usize;
        let item_height =
            (space_xxxs + icon_sizes.grid() + space_xxxs + text_height + space_xxxs) as usize;

        let (width, height) = match self.size_opt.get() {
            Some(size) => (
                (size.width.floor() as usize)
                    .saturating_sub(2 * (space_xxs as usize))
                    .max(item_width),
                (size.height.floor() as usize).max(item_height),
            ),
            None => (item_width, item_height),
        };

        let (cols, column_spacing) = {
            let width_m1 = width.saturating_sub(item_width);
            let cols_m1 = width_m1 / (item_width + grid_spacing as usize);
            let cols = cols_m1 + 1;
            let spacing = width_m1
                .checked_div(cols_m1)
                .unwrap_or(0)
                .saturating_sub(item_width);
            (cols, spacing as u16)
        };

        let rows = {
            let height_m1 = height.saturating_sub(item_height);
            let rows_m1 = height_m1 / (item_height + grid_spacing as usize);
            rows_m1 + 1
        };

        let visible_rect = {
            // Use cached content height to clamp scroll offset after resize
            let max_scroll_y = self
                .content_height_opt
                .get()
                .map(|ch| (ch - height as f32).max(0.0))
                .unwrap_or(f32::MAX);
            let scroll_y = self
                .scroll_opt
                .map(|o| o.y.min(max_scroll_y).max(0.0))
                .unwrap_or(0.0);
            let point = Point::new(0.0, scroll_y);
            let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
            Rectangle::new(point, size)
        };

        let mut grid = widget::grid()
            .column_spacing(column_spacing)
            .row_spacing(grid_spacing)
            .padding(space_xxs.into());
        let mut dnd_items: Vec<(usize, (usize, usize), &Item)> = Vec::new();
        let mut drag_w_i = usize::MAX;
        let mut drag_n_i = usize::MAX;
        let mut drag_e_i = 0;
        let mut drag_s_i = 0;

        let mut column = widget::column::with_capacity(2);
        if let Some(items) = self.column_sort() {
            let mut count = 0;
            let mut col = 0;
            let mut row = 0;
            let mut page_row = 0;
            let mut hidden = 0;
            let mut grid_elements = Vec::new();
            for &(i, item) in &items {
                if !show_hidden && item.hidden {
                    item.state.pos_opt.set(None);
                    item.state.rect_opt.set(None);
                    hidden += 1;
                    continue;
                }
                item.state.pos_opt.set(Some((row, col)));
                let item_rect = Rectangle::new(
                    Point::new(
                        (col * (item_width + column_spacing as usize) + space_xxs as usize) as f32,
                        (row * (item_height + grid_spacing as usize) + space_xxs as usize) as f32,
                    ),
                    Size::new(item_width as f32, item_height as f32),
                );
                item.state.rect_opt.set(Some(item_rect));

                while grid_elements.len() <= row {
                    grid_elements.push(Vec::new());
                }

                // Only build elements if visible (for performance)
                if item_rect.intersects(&visible_rect) {
                    let difference = differences
                        .and_then(|differences| differences.get(i).copied())
                        .unwrap_or_default();
                    // Results from several folders can share a name: say where each is
                    let mut tooltip = match item.path_opt().filter(|_| self.offers_item_location())
                    {
                        Some(path) => path.display().to_string(),
                        None => item.name.clone(),
                    };
                    let git_badge = self.git_badge(item);
                    let descriptions = [
                        difference.description(),
                        git_badge.map(GitBadge::description),
                    ];
                    for description in descriptions.into_iter().flatten() {
                        tooltip = format!("{tooltip}\n{description}");
                    }
                    let buttons: Vec<Element<Message>> = vec![
                        widget::button::custom(with_badges(
                            widget::icon::icon(item.icon_handle_grid.clone())
                                .content_fit(ContentFit::Contain)
                                .size(icon_sizes.grid()),
                            icon_sizes.grid(),
                            item.is_symlink,
                            git_badge,
                        ))
                        .padding(space_xxxs)
                        .class(button_style(
                            item.state.selected,
                            item.state.highlighted,
                            item.state.cut,
                            false,
                            false,
                            false,
                        ))
                        .into(),
                        widget::tooltip(
                            widget::button::custom(mark_difference(
                                Item::grid_display_name(&item.display_name),
                                difference.any(),
                                item.state.selected,
                                difference.name_style(),
                            ))
                            .id(item.state.button_id.clone())
                            .padding([0, space_xxxs])
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                !self.unfocused_pane,
                                true,
                                matches!(self.mode, Mode::Desktop),
                            )),
                            widget::text::body(tooltip),
                            widget::tooltip::Position::Bottom,
                        )
                        .into(),
                    ];

                    let mut column = widget::column::with_capacity(buttons.len())
                        .align_x(Alignment::Center)
                        .height(Length::Fixed(item_height as f32))
                        .width(Length::Fixed(item_width as f32));
                    for button in buttons {
                        column = column.push(
                            mouse_area::MouseArea::new(button)
                                .on_right_press_no_capture()
                                .on_right_press(move |point_opt| {
                                    Message::RightClick(point_opt, Some(i))
                                }),
                        );
                    }

                    let column: Element<Message> =
                        if item.metadata.is_dir() && item.location_opt.is_some() {
                            self.dnd_dest(&item.location_opt.clone().unwrap(), column, modifiers)
                        } else {
                            column.into()
                        };

                    if item.state.selected {
                        dnd_items.push((i, (row, col), item));
                        drag_w_i = drag_w_i.min(col);
                        drag_n_i = drag_n_i.min(row);
                        drag_e_i = drag_e_i.max(col);
                        drag_s_i = drag_s_i.max(row);
                    }
                    let mouse_area = crate::mouse_area::MouseArea::new(column)
                        .on_press(move |_| Message::Click(Some(i)))
                        .on_double_click(move |_| Message::DoubleClick(Some(i)))
                        .on_release(move |_| Message::ClickRelease(Some(i)))
                        .on_middle_press(move |_| Message::MiddleClick(i))
                        .on_enter(move || Message::HighlightActivate(i))
                        .on_exit(move || Message::HighlightDeactivate(i));
                    grid_elements[row].push(Element::from(mouse_area));
                } else {
                    // Add a spacer if the row is empty, so scroll works
                    if grid_elements[row].is_empty() {
                        grid_elements[row].push(Element::from(
                            widget::column::with_capacity(0)
                                .width(Length::Fill)
                                .height(Length::Fixed(item_height as f32)),
                        ));
                    }
                }

                count += 1;
                if matches!(self.mode, Mode::Desktop) {
                    row += 1;
                    if row >= page_row + rows {
                        row = 0;
                        col += 1;
                    }
                    if col >= cols {
                        col = 0;
                        page_row += rows;
                        row = page_row;
                    }
                } else {
                    col += 1;
                    if col >= cols {
                        col = 0;
                        row += 1;
                    }
                }
            }

            for row_elements in grid_elements {
                for element in row_elements {
                    grid = grid.push(element);
                }
                grid = grid.insert_row();
            }

            if count == 0 {
                return (None, self.empty_view(hidden > 0), false);
            }

            column = column.push(grid);

            //TODO: HACK If we don't reach the bottom of the view, go ahead and add a spacer to do that
            {
                let mut max_bottom = 0;
                for (_, item) in items {
                    if let Some(rect) = item.state.rect_opt.get() {
                        let bottom = (rect.y + rect.height).ceil() as usize;
                        if bottom > max_bottom {
                            max_bottom = bottom;
                        }
                    }
                }

                // Cache content height for scroll clamping on next frame
                self.content_height_opt.set(Some(max_bottom as f32));

                let top_deduct = 7 * (space_xxs as usize);

                self.item_view_size_opt
                    .set(self.size_opt.get().map(|s| Size {
                        width: s.width,
                        height: s.height - top_deduct as f32,
                    }));

                let spacer_height = height.saturating_sub(max_bottom + top_deduct);
                if spacer_height > 0 {
                    column = column.push(widget::container(
                        space::vertical().height(Length::Fixed(spacer_height as f32)),
                    ));
                }
            }
        }

        let drag_list = (!dnd_items.is_empty()).then(|| {
            let mut dnd_grid = widget::grid()
                .column_spacing(column_spacing)
                .row_spacing(grid_spacing)
                .padding(space_xxs.into());

            let mut dnd_item_i = 0;
            for r in drag_n_i..=drag_s_i {
                dnd_grid = dnd_grid.insert_row();
                for c in drag_w_i..=drag_e_i {
                    let Some((i, (row, col), item)) = dnd_items.get(dnd_item_i) else {
                        break;
                    };
                    if *row == r && *col == c {
                        let buttons = vec![
                            widget::button::custom(
                                widget::icon::icon(item.icon_handle_grid.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_sizes.grid()),
                            )
                            .on_press(Message::Click(Some(*i)))
                            .padding(space_xxxs)
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                false,
                                false,
                                false,
                            )),
                            widget::button::custom(Item::grid_display_name(
                                item.display_name.clone(),
                            ))
                            .id(item.state.button_id.clone())
                            .on_press(Message::Click(Some(*i)))
                            .padding([0, space_xxxs])
                            .class(button_style(
                                item.state.selected,
                                item.state.highlighted,
                                item.state.cut,
                                !self.unfocused_pane,
                                true,
                                false,
                            )),
                        ];

                        let column =
                            widget::column::with_children(buttons.into_iter().map(Element::from))
                                .align_x(Alignment::Center)
                                .height(Length::Fixed(item_height as f32))
                                .width(Length::Fixed(item_width as f32));

                        dnd_grid = dnd_grid.push(column);
                        dnd_item_i += 1;
                    } else {
                        dnd_grid = dnd_grid.push(
                            widget::container(space::vertical().height(item_width as f32))
                                .height(Length::Fixed(item_height as f32)),
                        );
                    }
                }
            }
            Element::from(dnd_grid)
        });

        let mouse_area = mouse_area::MouseArea::new(column.width(Length::Fill))
            .on_press(|_| Message::Click(None))
            .on_auto_scroll(Message::AutoScroll)
            .on_drag(move |rect_opt| self.on_drag(rect_opt))
            .on_drag_end(|_| Message::DragEnd)
            .show_drag_rect(self.mode.multiple())
            .on_release(|_| Message::ClickRelease(None));

        (drag_list, mouse_area.into(), true)
    }

    pub fn list_view(
        &self,
        modifiers: Modifiers,
        differences: Option<&[Difference]>,
    ) -> (
        Option<Element<'static, Message>>,
        Element<'_, Message>,
        bool,
    ) {
        let cosmic_theme::Spacing {
            space_s, space_xxs, ..
        } = theme::spacing();

        let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
        let list_columns = self.list_columns();
        let ListMetrics {
            condensed,
            is_search,
            icon_size,
            row_height,
        } = self.list_metrics();
        let layout = self.arrange_list();

        let mut column = widget::column::with_capacity(3);
        let mut y: f32 = 0.0;

        let rule_padding = theme::active().cosmic().corner_radii.radius_xs[0] as u16;

        let visible_rect = {
            // Use cached content height to clamp scroll offset after resize. Collapsing a
            // section shortens the list at once, so a grouped list uses the new height.
            let content_height = match &layout {
                Some(layout) if self.group_by() != GroupBy::None => Some(layout.height),
                _ => self.content_height_opt.get(),
            };
            let max_scroll_y = content_height
                .map(|ch| (ch - size.height).max(0.0))
                .unwrap_or(f32::MAX);
            let scroll_y = self
                .scroll_opt
                .map(|o| o.y.min(max_scroll_y).max(0.0))
                .unwrap_or(0.0);
            let point = Point::new(0.0, scroll_y);
            let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
            Rectangle::new(point, size)
        };

        let mut drag_items = Vec::new();
        let folder_sizes = self.folder_sizes_offered();
        let exact_sizes = self.config.exact_sizes;
        let bytes_label = |bytes| size_label(bytes, exact_sizes);
        if let Some(layout) = layout {
            if layout.entries.is_empty() {
                return (None, self.empty_view(layout.hidden > 0), false);
            }
            y = layout.height;

            for (position, entry) in layout.entries.into_iter().enumerate() {
                if position > 0 {
                    column = column
                        .push(widget::container(rule::horizontal(1)).padding([0, rule_padding]));
                }

                let (i, item, item_rect) = match entry {
                    ListEntry::Item { index, item, rect } => (index, item, rect),
                    ListEntry::Header { key, count, rect } => {
                        let height = Length::Fixed(f32::from(GROUP_HEADER_HEIGHT));
                        column = column.push(if rect.intersects(&visible_rect) {
                            // Keeps the dragged rows as far apart as they are listed
                            if !drag_items.is_empty() {
                                drag_items.push(space::vertical().height(height).into());
                            }
                            self.group_header_view(&key, count)
                        } else {
                            widget::column::with_capacity(0)
                                .width(Length::Fill)
                                .height(height)
                                .into()
                        });
                        continue;
                    }
                };

                // Only build elements if visible (for performance)
                let button_row = if item_rect.intersects(&visible_rect) {
                    let difference = differences
                        .and_then(|differences| differences.get(i).copied())
                        .unwrap_or_default();
                    let selected = item.state.selected;
                    let name = |text| {
                        mark_difference(text, difference.any(), selected, difference.name_style())
                    };
                    let modified_text = match &item.metadata {
                        ItemMetadata::Path { metadata, .. } => match metadata.modified() {
                            Ok(time) => self.format_time(time).to_string(),
                            Err(_) => String::new(),
                        },
                        ItemMetadata::Trash { entry, .. } => match entry.time_deleted {
                            Some(time) => self.format_time(time).to_string(),
                            None => String::new(),
                        },
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath { .. } => match item.metadata.modified() {
                            Some(mtime) => self.format_time(mtime).to_string(),
                            None => String::new(),
                        },
                        _ => String::new(),
                    };

                    let folder_size = folder_sizes.then(|| self.folder_size_cell(item)).flatten();
                    let counting = matches!(folder_size, Some(SizeCell::Counting(_)));
                    let size_text = match &item.metadata {
                        _ if folder_size.is_some() => folder_size
                            .map(|cell| cell.label(exact_sizes))
                            .unwrap_or_default(),
                        ItemMetadata::Path {
                            metadata,
                            children_opt,
                        } => {
                            if metadata.is_dir() {
                                //TODO: translate
                                if let Some(children) = children_opt {
                                    if *children == 1 {
                                        format!("{children} item")
                                    } else {
                                        format!("{children} items")
                                    }
                                } else {
                                    String::new()
                                }
                            } else {
                                bytes_label(metadata.len())
                            }
                        }
                        ItemMetadata::Trash { size, .. } => match size {
                            TrashItemSize::Entries(entries) => {
                                //TODO: translate
                                if *entries == 1 {
                                    format!("{entries} item")
                                } else {
                                    format!("{entries} items")
                                }
                            }
                            TrashItemSize::Bytes(bytes) => bytes_label(*bytes),
                        },
                        ItemMetadata::SimpleDir { entries } => {
                            //TODO: translate
                            if *entries == 1 {
                                format!("{entries} item")
                            } else {
                                format!("{entries} items")
                            }
                        }
                        ItemMetadata::SimpleFile { size } => bytes_label(*size),
                        #[cfg(feature = "gvfs")]
                        ItemMetadata::GvfsPath {
                            size_opt,
                            children_opt,
                            is_dir,
                            ..
                        } => {
                            if *is_dir {
                                // Children are not counted on remote filesystems
                                match children_opt {
                                    //TODO: translate
                                    Some(1) => "1 item".to_string(),
                                    Some(child_count) => format!("{child_count} items"),
                                    None => String::new(),
                                }
                            } else {
                                bytes_label(size_opt.unwrap_or_default())
                            }
                        }
                    };

                    // The cells right of Name, in the order and widths of the header
                    let column_cells = || -> Vec<Element<'static, Message>> {
                        list_columns
                            .columns
                            .iter()
                            .map(|&(column, width)| {
                                let value = match column {
                                    HeadingOptions::Name => String::new(),
                                    HeadingOptions::Modified | HeadingOptions::TrashedOn => {
                                        modified_text.clone()
                                    }
                                    HeadingOptions::Created => item
                                        .metadata
                                        .created()
                                        .map(|time| self.format_time(time).to_string())
                                        .unwrap_or_default(),
                                    HeadingOptions::Type => item.type_label(),
                                    HeadingOptions::Size => size_text.clone(),
                                    HeadingOptions::Owner => self
                                        .owner_label(item)
                                        .map(Cow::into_owned)
                                        .unwrap_or_default(),
                                    HeadingOptions::Permissions => item
                                        .metadata
                                        .permissions()
                                        .map(permissions_label)
                                        .unwrap_or_default(),
                                    HeadingOptions::Extension => {
                                        item.extension().unwrap_or_default().to_owned()
                                    }
                                };
                                let text = widget::text::body(value)
                                    .wrapping(text::Wrapping::None)
                                    .ellipsize(text::Ellipsize::End(
                                        text::EllipsizeHeightLimit::Lines(1),
                                    ));
                                let text = match column {
                                    HeadingOptions::Modified => mark_difference(
                                        text,
                                        difference.newer,
                                        selected,
                                        compare::newer_text,
                                    ),
                                    HeadingOptions::Size => mark_difference(
                                        text,
                                        difference.size_differs,
                                        selected,
                                        compare::size_text,
                                    ),
                                    _ => text,
                                };
                                if column == HeadingOptions::Size && counting {
                                    // A still icon: an animated spinner would redraw the whole
                                    // list on every frame for as long as the walk takes
                                    widget::row::with_children([
                                        widget::icon::from_name("emblem-synchronizing-symbolic")
                                            .size(14)
                                            .icon()
                                            .into(),
                                        text.into(),
                                    ])
                                    .align_y(Alignment::Center)
                                    .spacing(space_xxs)
                                    .width(Length::Fixed(width))
                                    .into()
                                } else {
                                    text.width(Length::Fixed(width)).into()
                                }
                            })
                            .collect()
                    };

                    let icon = |handle: &widget::icon::Handle| {
                        with_badges(
                            widget::icon::icon(handle.clone())
                                .content_fit(ContentFit::Contain)
                                .size(icon_size),
                            icon_size,
                            item.is_symlink,
                            self.git_badge(item),
                        )
                    };
                    let row = if condensed {
                        widget::row::with_children([
                            icon(&item.icon_handle_list_condensed),
                            widget::column::with_children([
                                name(Item::list_display_name(item.display_name.clone())).into(),
                                mark_difference(
                                    widget::text::caption(format!("{modified_text} - {size_text}")),
                                    difference.newer || difference.size_differs,
                                    selected,
                                    if difference.newer {
                                        compare::newer_text
                                    } else {
                                        compare::size_text
                                    },
                                )
                                .into(),
                            ])
                            .into(),
                        ])
                        .height(Length::Fixed(f32::from(row_height)))
                        .align_y(Alignment::Center)
                        .spacing(space_xxs)
                    } else if is_search {
                        widget::row::with_children([
                            icon(&item.icon_handle_list_condensed),
                            widget::column::with_children([
                                name(
                                    Item::list_display_name(item.display_name.clone()).ellipsize(
                                        text::Ellipsize::Middle(text::EllipsizeHeightLimit::Lines(
                                            1,
                                        )),
                                    ),
                                )
                                .into(),
                                widget::text::caption(match item.path_opt() {
                                    Some(path) => path.display().to_string(),
                                    None => String::new(),
                                })
                                .ellipsize(text::Ellipsize::Middle(
                                    text::EllipsizeHeightLimit::Lines(1),
                                ))
                                .into(),
                            ])
                            .width(Length::Fill)
                            .into(),
                        ])
                        .extend(column_cells())
                        .height(Length::Fixed(f32::from(row_height)))
                        .align_y(Alignment::Center)
                        .spacing(space_xxs)
                    } else {
                        widget::row::with_children([
                            icon(&item.icon_handle_list),
                            name(Item::list_display_name(item.display_name.clone()))
                                .width(Length::Fill)
                                .into(),
                        ])
                        .extend(column_cells())
                        .height(Length::Fixed(f32::from(row_height)))
                        .align_y(Alignment::Center)
                        .spacing(space_xxs)
                    };

                    let button =
                        |row| {
                            let mouse_area = crate::mouse_area::MouseArea::new(
                                widget::button::custom(row)
                                    .width(Length::Fill)
                                    .id(item.state.button_id.clone())
                                    .padding([0, space_xxs])
                                    .class(button_style(
                                        item.state.selected,
                                        item.state.highlighted,
                                        item.state.cut,
                                        !self.unfocused_pane,
                                        true,
                                        false,
                                    )),
                            )
                            .on_press(move |_| Message::Click(Some(i)))
                            .on_double_click(move |_| Message::DoubleClick(Some(i)))
                            .on_release(move |_| Message::ClickRelease(Some(i)))
                            .on_middle_press(move |_| Message::MiddleClick(i))
                            .on_enter(move || Message::HighlightActivate(i))
                            .on_exit(move || Message::HighlightDeactivate(i));

                            mouse_area.on_right_press_no_capture().on_right_press(
                                move |point_opt| Message::RightClick(point_opt, Some(i)),
                            )
                        };

                    let button_row = button(row.into());
                    let button_row: Element<_> = if item.metadata.is_dir()
                        && let Some(location) = item.location_opt.as_ref()
                    {
                        self.dnd_dest(location, button_row, modifiers)
                    } else {
                        button_row.into()
                    };

                    if item.state.selected || !drag_items.is_empty() {
                        let dnd_row = if !item.state.selected {
                            Element::from(
                                space::vertical().height(Length::Fixed(f32::from(row_height))),
                            )
                        } else if condensed {
                            widget::row::with_children([
                                widget::icon::icon(item.icon_handle_list_condensed.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_size)
                                    .into(),
                                widget::column::with_children([
                                    Item::list_display_name(item.display_name.clone()).into(),
                                    widget::text::body(format!("{modified_text} - {size_text}"))
                                        .into(),
                                ])
                                .into(),
                            ])
                            .align_y(Alignment::Center)
                            .spacing(space_xxs)
                            .into()
                        } else if is_search {
                            widget::row::with_children([
                                widget::icon::icon(item.icon_handle_list_condensed.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_size)
                                    .into(),
                                widget::column::with_children([
                                    Item::list_display_name(item.display_name.clone())
                                        .ellipsize(text::Ellipsize::Middle(
                                            text::EllipsizeHeightLimit::Lines(1),
                                        ))
                                        .into(),
                                    widget::text::caption(match item.path_opt() {
                                        Some(path) => path.display().to_string(),
                                        None => String::new(),
                                    })
                                    .ellipsize(text::Ellipsize::Middle(
                                        text::EllipsizeHeightLimit::Lines(1),
                                    ))
                                    .into(),
                                ])
                                .width(Length::Fill)
                                .into(),
                            ])
                            .extend(column_cells())
                            .align_y(Alignment::Center)
                            .spacing(space_xxs)
                            .into()
                        } else {
                            widget::row::with_children([
                                widget::icon::icon(item.icon_handle_list.clone())
                                    .content_fit(ContentFit::Contain)
                                    .size(icon_size)
                                    .into(),
                                Item::list_display_name(item.display_name.clone())
                                    .width(Length::Fill)
                                    .into(),
                            ])
                            .extend(column_cells())
                            .align_y(Alignment::Center)
                            .spacing(space_xxs)
                            .into()
                        };
                        if item.state.selected {
                            drag_items.push(
                                widget::container(button(dnd_row))
                                    .width(Length::Shrink)
                                    .into(),
                            );
                        } else {
                            drag_items.push(dnd_row);
                        }
                    }

                    button_row
                } else {
                    widget::column::with_capacity(0)
                        .width(Length::Fill)
                        .height(Length::Fixed(f32::from(row_height)))
                        .into()
                };

                column = column.push(button_row);
            }

            // Cache content height for scroll clamping on next frame
            self.content_height_opt.set(Some(y));
        }
        //TODO: HACK If we don't reach the bottom of the view, go ahead and add a spacer to do that
        {
            let top_deduct = (if condensed || is_search { 6 } else { 9 }) * space_xxs;

            self.item_view_size_opt
                .set(self.size_opt.get().map(|s| Size {
                    width: s.width,
                    height: s.height - f32::from(top_deduct),
                }));

            let spacer_height = size.height - y - f32::from(top_deduct);
            if spacer_height > 0. {
                column = column.push(widget::container(space::vertical().height(spacer_height)));
            }
        }
        let drag_col = (!drag_items.is_empty())
            .then(|| Element::from(widget::column::with_children(drag_items)));

        let mouse_area = mouse_area::MouseArea::new(column.padding([0, space_s]))
            .with_id(Id::new(format!("{}-list-view", self.scrollable_id)))
            .on_press(|_| Message::Click(None))
            .on_auto_scroll(Message::AutoScroll)
            .on_drag(move |rect_opt| self.on_drag(rect_opt))
            .on_drag_end(|_| Message::DragEnd)
            .show_drag_rect(self.mode.multiple())
            .on_release(|_| Message::ClickRelease(None));

        (drag_col, mouse_area.into(), true)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn view_responsive<'a>(
        &'a self,
        key_binds: &'a HashMap<KeyBind, Action>,
        modifiers: &'a Modifiers,
        size: Size,
        clipboard_paste_available: bool,
        context_actions: &'a [ContextActionPreset],
        templates: &'a Templates,
        differences: Option<&[Difference]>,
    ) -> Element<'a, Message> {
        // Update cached size, which the item views fill: the status bar is not theirs
        let status_bar = matches!(self.mode, Mode::App);
        let mut view_size = size;
        if status_bar {
            view_size.height = (view_size.height - status_bar::STATUS_BAR_HEIGHT).max(0.0);
        }
        self.size_opt.set(Some(view_size));

        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_xs,
            ..
        } = theme::spacing();

        let location_view_opt = if matches!(self.mode, Mode::Desktop) {
            None
        } else {
            Some(self.location_view(*modifiers))
        };
        let (drag_list, mut item_view, can_scroll) = match self.config.view {
            View::Grid => self.grid_view(*modifiers, differences),
            View::List => self.list_view(*modifiers, differences),
        };
        item_view = widget::container(item_view).width(Length::Fill).into();
        let files = self
            .items_opt
            .as_ref()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        if item.state.selected {
                            item.path_opt().cloned()
                        } else {
                            None
                        }
                    })
                    .collect::<Box<[PathBuf]>>()
            })
            .unwrap_or_default();
        let item_view = DndSource::<Message, ClipboardCopy>::with_id(
            item_view,
            Id::new(format!("{}-tab-view", self.scrollable_id)),
        );

        let view = self.config.view;
        let item_view = match drag_list {
            Some(drag_list) if self.selected_clicked => {
                let drag_list = RcElementWrapper::new(drag_list);
                item_view
                    .drag_content(move || {
                        ClipboardCopy::new(crate::clipboard::ClipboardKind::Copy, &files)
                    })
                    .drag_icon(move |_| {
                        let state: tree::State = Widget::<Message, _, _>::state(&drag_list);
                        (
                            Element::from(drag_list.clone()).map(|_m| ()),
                            state,
                            match view {
                                // offset by grid padding so that we grab the top left corner of the item in the drag grid.
                                View::Grid => Vector::new(
                                    f32::from(space_xxs).mul_add(-3.0, -f32::from(space_xxxs)),
                                    -4. * f32::from(space_xxxs),
                                ),
                                View::List => Vector::ZERO,
                            },
                        )
                    })
            }
            _ => item_view,
        };

        let tab_location = self.location.clone();
        let mouse_area = mouse_area::MouseArea::new(item_view)
            .on_press(move |_point_opt| Message::Click(None))
            .on_release(|_| Message::ClickRelease(None))
            .on_resize(Message::Resize)
            .on_back_press(move |_point_opt| Message::GoPrevious)
            .on_forward_press(move |_point_opt| Message::GoNext)
            .on_scroll(|delta| respond_to_scroll_direction(delta, modifiers))
            .on_right_press(|_| Message::RightClickBackground);

        let items_area: Element<'_, Message> = if can_scroll {
            // FIXME: new responsive widget will remove the state from the scrollable
            // id_container with custom id forces the state to be extracted in a diff
            // pre-processing step
            let scrollable = widget::id_container(
                widget::scrollable(mouse_area)
                    .id(self.scrollable_id.clone())
                    .on_scroll(Message::Scroll)
                    .width(Length::Fill)
                    .height(Length::Fill),
                widget::Id::new(format!("{}-scrollable", self.scrollable_id)),
            );
            // The empty area between the items takes drops for this folder, so the edge
            // scroll knows every target under the files when the items move under them
            let items = drop_target(&self.location, scrollable, *modifiers);
            EdgeScroll::new(items, ClipboardPaste::allowed(), Message::AutoScroll).into()
        } else {
            mouse_area.into()
        };

        // Wrap the scrollable, not its content, so the popup anchors in window coordinates
        let mut context_menu = widget::context_menu(
            items_area,
            Some(menu::context_menu(
                self,
                key_binds,
                modifiers,
                clipboard_paste_available,
                context_actions,
                templates,
            )),
        )
        .item_width(cosmic::widget::menu::ItemWidth::Uniform(360))
        .on_surface_action(Message::Surface);
        if let Some(window_id) = self.window_id {
            context_menu = context_menu.window_id(window_id);
        }

        let mut tab_column = widget::column::with_capacity(4);
        if let Some(location_view) = location_view_opt {
            tab_column = tab_column.push(location_view);
        }
        tab_column = if status_bar {
            // Keeps the status bar at the bottom whatever the items need
            tab_column.push(widget::container(context_menu).height(Length::Fill))
        } else {
            tab_column.push(context_menu)
        };
        match &self.location {
            Location::Trash | Location::Search(SearchLocation::Trash, ..) => {
                if let Some(items) = self.items_opt()
                    && !items.is_empty()
                {
                    tab_column = tab_column.push(
                        widget::layer_container(widget::row::with_children([
                            widget::space::horizontal().into(),
                            widget::button::standard(fl!("empty-trash"))
                                .on_press(Message::EmptyTrash)
                                .into(),
                        ]))
                        .padding([space_xxs, space_xs])
                        .layer(cosmic_theme::Layer::Primary)
                        .apply(widget::container)
                        .padding([0, 0, 7, 0]),
                    );
                }
            }
            Location::Recents | Location::Search(SearchLocation::Recents, ..) => {
                if let Some(items) = self.items_opt()
                    && !items.is_empty()
                {
                    tab_column = tab_column.push(
                        widget::layer_container(widget::row::with_children([
                            widget::space::horizontal().into(),
                            widget::button::standard(fl!("clear-recents-history"))
                                .on_press(Message::ClearRecents)
                                .into(),
                        ]))
                        .padding([space_xxs, space_xs])
                        .layer(cosmic_theme::Layer::Primary)
                        .apply(widget::container)
                        .padding([0, 0, 7, 0]),
                    );
                }
            }
            Location::Network(uri, _display_name, _path) if uri == "network:///" => {
                tab_column = tab_column.push(
                    widget::layer_container(widget::row::with_children([
                        widget::space::horizontal().into(),
                        widget::button::standard(fl!("add-network-drive"))
                            .on_press(Message::AddNetworkDrive)
                            .into(),
                    ]))
                    .padding([space_xxs, space_xs])
                    .layer(cosmic_theme::Layer::Primary)
                    .apply(widget::container)
                    .padding([0, 0, 7, 0]),
                );
            }
            _ => {}
        }
        // Notes under search results on what the search left out
        let mut search_notes = Vec::new();
        if self.search_stopped() {
            search_notes.push(fl!("search-stopped-partial"));
        }
        if matches!(self.location, Location::Search(..))
            && self.search_outcome.pdf_extractor_missing
        {
            search_notes.push(fl!(
                "search-pdf-extractor-missing",
                program = crate::scan::PDF_EXTRACTOR
            ));
        }
        for note in search_notes {
            tab_column = tab_column.push(
                widget::layer_container(
                    widget::row::with_children([
                        widget::icon::from_name("dialog-warning-symbolic")
                            .size(16)
                            .icon()
                            .into(),
                        widget::text::body(note).into(),
                    ])
                    .align_y(Alignment::Center)
                    .spacing(space_xxs),
                )
                .padding([space_xxs, space_xs])
                .layer(cosmic_theme::Layer::Primary)
                .width(Length::Fill),
            );
        }
        if status_bar {
            tab_column = tab_column.push(self.status_bar());
        }
        let mut tab_view = widget::container(tab_column)
            .height(Length::Fill)
            .width(Length::Fill);

        // Desktop will not show DnD indicator
        if self.dnd_hovered.as_ref().map(|(l, _)| l) == Some(&tab_location)
            && !matches!(self.mode, Mode::Desktop)
        {
            tab_view = tab_view.style(|t| {
                let mut a = widget::container::Style::default();
                let c = t.cosmic();
                a.border = cosmic::iced::core::Border {
                    color: (c.accent_color()).into(),
                    width: 1.,
                    radius: c.radius_0().into(),
                };
                a
            });
        }

        drop_target(&tab_location, tab_view, *modifiers).into()
    }
    pub fn multi_preview_view<'a>(
        &'a self,
        mime_app_cache_opt: Option<&'a mime_app::MimeAppCache>,
    ) -> Element<'a, Message> {
        let cosmic_theme::Spacing {
            space_xxxs,
            space_m,
            ..
        } = theme::spacing();

        let mut column = widget::column::with_capacity(4).spacing(space_m);

        let handle = widget::icon::from_name("text-x-generic")
            .size(IconSizes::default().grid())
            .handle();

        let icon = widget::icon::icon(handle.clone())
            .content_fit(ContentFit::Contain)
            .size(IconSizes::default().grid());

        let icon_container1 = widget::container(icon.clone()).padding(padding::bottom(10).left(10));
        let icon_container2 =
            widget::container(icon.clone()).padding(padding::top(5).bottom(5).left(5).right(5));
        let icon_container3 = widget::container(icon).padding(padding::top(10).right(10));
        let stack = stack![icon_container1, icon_container2, icon_container3];

        column = column.push(
            widget::container(stack)
                .center_x(Length::Fill)
                .max_height(THUMBNAIL_SIZE as f32),
        );

        let selected_items: Vec<&Item> = self.items_opt().map_or(Vec::new(), |items| {
            items
                .iter()
                .filter(|item| {
                    if item.state.selected {
                        item.location_opt
                            .as_ref()
                            .and_then(Location::path_opt)
                            .is_some()
                    } else {
                        false
                    }
                })
                .collect()
        });

        let mut details = widget::column::with_capacity(3).spacing(space_xxxs);
        details = details.push(widget::text::body(fl!(
            "items",
            items = selected_items.len()
        )));

        let mut total = DirProgress::default();
        let mut mime_type_counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut user_name: BTreeSet<String> = BTreeSet::new();
        let mut mode_user: BTreeSet<u32> = BTreeSet::new();
        let mut group_name: BTreeSet<String> = BTreeSet::new();
        let mut mode_group: BTreeSet<u32> = BTreeSet::new();
        let mut mode_other: BTreeSet<u32> = BTreeSet::new();
        // Selected folders that can be counted, and those not yet asked about
        let mut folders = Vec::new();
        let mut uncounted = Vec::new();
        let mut counting = false;
        let mut partial = false;

        for item in selected_items.iter() {
            *mime_type_counts.entry(item.mime.to_string()).or_insert(0) += 1;

            if let Some(metadata) = item.file_metadata() {
                if metadata.is_dir() {
                    if let Some(path) = item.path_opt().filter(|_| item.countable) {
                        folders.push(path.clone());
                        match self.dir_size(item) {
                            None => uncounted.push(path.clone()),
                            Some(DirSize::Calculating(_, progress)) => {
                                counting = true;
                                total = total.saturating_add(*progress);
                            }
                            Some(DirSize::Directory {
                                counted,
                                partial: unread,
                            }) => {
                                partial |= unread;
                                total = total.saturating_add(*counted);
                            }
                            Some(DirSize::Error(_)) => partial = true,
                        }
                    } else {
                        partial = true;
                    }
                } else {
                    total = total.saturating_add(DirProgress {
                        bytes: metadata.len(),
                        files: 1,
                    });
                }
                let mode = metadata.mode();
                user_name.insert(
                    uzers::get_user_by_uid(metadata.uid())
                        .and_then(|user| user.name().to_str().map(ToOwned::to_owned))
                        .unwrap_or_default(),
                );
                mode_user.insert(get_mode_part(mode, MODE_SHIFT_USER));
                group_name.insert(
                    uzers::get_group_by_gid(metadata.gid())
                        .and_then(|group| group.name().to_str().map(ToOwned::to_owned))
                        .unwrap_or_default(),
                );
                mode_group.insert(get_mode_part(mode, MODE_SHIFT_GROUP));
                mode_other.insert(get_mode_part(mode, MODE_SHIFT_OTHER));
            }
        }
        let mut mime_types: Vec<(String, u64)> = mime_type_counts.into_iter().collect();
        mime_types.sort_by(|(_, v1), (_, v2)| v2.cmp(v1));

        // Limit the number of displayed mime types
        let limit = usize::min(10, mime_types.len());

        let mut mime_type_strings: Vec<String> = mime_types[..limit]
            .iter()
            .map(|(mime, count)| format!("{} ({})", mime, count))
            .collect();

        if mime_types.len() > limit {
            mime_type_strings.push("...".to_string());
        }

        details = details.push(widget::text::body(fl!(
            "type",
            mime = mime_type_strings.join(", ")
        )));

        let size = if counting {
            total.label()
        } else if !uncounted.is_empty() {
            fl!("dir-size-not-calculated")
        } else if partial || !folders.is_empty() {
            total.counted_label(partial)
        } else {
            format_size(total.bytes)
        };

        details = details.push(widget::text::body(fl!("item-size", size = size)));

        let action = if !uncounted.is_empty() {
            Some((fl!("calculate"), uncounted))
        } else if !counting && !folders.is_empty() {
            Some((fl!("recalculate"), folders))
        } else {
            None
        };
        if let Some((label, paths)) = action {
            details = details
                .push(widget::button::standard(label).on_press(Message::CalculateDirSizes(paths)));
        }

        column = column.push(details);

        column = column.push(widget::button::standard(fl!("open")).on_press(Message::Open(None)));

        let mut settings = Vec::new();
        // Only allow modifying open-with if all mime types are the same
        if mime_types.len() == 1
            && let Some(mime) = mime_types
                .first()
                .and_then(|(mime, _)| mime.parse::<Mime>().ok())
            && let Some(mime_app_cache) = mime_app_cache_opt
        {
            let mime_apps = mime_app_cache.get_apps_for_mime(&mime, false);
            if !mime_apps.is_empty() {
                let mime_closure = mime.clone();
                let (names, icons) = mime_apps
                    .iter()
                    .map(|(app, _)| (Cow::Owned(app.name.clone()), app.icon()))
                    .collect::<(Vec<_>, Vec<_>)>();
                settings.push(
                    widget::settings::item::builder(fl!("open-with")).control(
                        Element::from(
                            widget::dropdown(
                                names,
                                mime_apps.iter().position(|(x, _)| x.is_default(&mime)),
                                move |index| (index, mime_closure.clone()),
                            )
                            .icons(Cow::Owned(icons)),
                        )
                        .map(move |(index, mime)| {
                            let mime_app = &mime_apps[index].0;
                            Message::SetOpenWith(mime, mime_app.id.clone())
                        }),
                    ),
                );
            }
        }

        // Only return mode part if it's the only one
        fn selected_mode_part(mut modes: BTreeSet<u32>) -> Option<usize> {
            match (modes.pop_first(), modes.pop_first()) {
                (Some(mode), None) => Some(mode.try_into().unwrap()),
                _ => None,
            }
        }

        // Convert a limited number of values from a set into a comma separated list
        fn join_set(set: BTreeSet<String>) -> String {
            let limit = 5;
            let mut title = set.into_iter().collect::<Vec<String>>();
            if title.len() > limit {
                title.truncate(limit);
                title.push("...".to_string());
            }
            title.join(", ")
        }

        let mode_part_user = selected_mode_part(mode_user);
        settings.push(
            widget::settings::item::builder(join_set(user_name))
                .description(fl!("owner"))
                .control(
                    widget::dropdown(
                        Cow::Borrowed(MODE_NAMES.as_slice()),
                        mode_part_user,
                        move |selected| {
                            Message::ShiftPermissions(
                                None,
                                MODE_SHIFT_USER,
                                selected.try_into().unwrap(),
                            )
                        },
                    )
                    .placeholder(fl!("mixed")),
                ),
        );

        let mode_part_group = selected_mode_part(mode_group);
        settings.push(
            widget::settings::item::builder(join_set(group_name))
                .description(fl!("group"))
                .control(
                    widget::dropdown(
                        Cow::Borrowed(MODE_NAMES.as_slice()),
                        mode_part_group,
                        move |selected| {
                            Message::ShiftPermissions(
                                None,
                                MODE_SHIFT_GROUP,
                                selected.try_into().unwrap(),
                            )
                        },
                    )
                    .placeholder(fl!("mixed")),
                ),
        );

        let mode_part_other = selected_mode_part(mode_other);
        settings.push(
            widget::settings::item::builder(fl!("other")).control(
                widget::dropdown(
                    Cow::Borrowed(MODE_NAMES.as_slice()),
                    mode_part_other,
                    move |selected| {
                        Message::ShiftPermissions(
                            None,
                            MODE_SHIFT_OTHER,
                            selected.try_into().unwrap(),
                        )
                    },
                )
                .placeholder(fl!("mixed")),
            ),
        );

        if !settings.is_empty() {
            let mut section = widget::settings::section();
            section = section.extend(settings);
            column = column.push(section);
        }

        column.into()
    }
    pub fn view<'a>(
        &'a self,
        key_binds: &'a HashMap<KeyBind, Action>,
        modifiers: &'a Modifiers,
        clipboard_paste_available: bool,
        context_actions: &'a [ContextActionPreset],
        templates: &'a Templates,
    ) -> Element<'a, Message> {
        self.view_compared(
            key_binds,
            modifiers,
            clipboard_paste_available,
            context_actions,
            templates,
            None,
        )
    }

    /// The view with each item marked by how it differs from the other pane of
    /// a split view; `differences` follow the order of the items.
    pub fn view_compared<'a>(
        &'a self,
        key_binds: &'a HashMap<KeyBind, Action>,
        modifiers: &'a Modifiers,
        clipboard_paste_available: bool,
        context_actions: &'a [ContextActionPreset],
        templates: &'a Templates,
        differences: Option<Rc<[Difference]>>,
    ) -> Element<'a, Message> {
        widget::responsive(move |size| {
            widget::id_container(
                self.view_responsive(
                    key_binds,
                    modifiers,
                    size,
                    clipboard_paste_available,
                    context_actions,
                    templates,
                    differences.as_deref(),
                ),
                Id::new(format!(
                    "tab-{}-{}",
                    self.scrollable_id, self.location_title
                )),
            )
            .into()
        })
        .into()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let jobs = self.thumb_config.jobs.get() as usize;
        let mut subscriptions = Vec::with_capacity(jobs + 3);

        // Kept apart so that they do not count towards the thumbnail jobs
        self.schedule_folder_sizes();
        let folder_sizes: Vec<_> = self.folder_sizes.borrow().subscriptions().collect();

        if let Some(items) = &self.items_opt {
            let visible_rect = {
                let point = match self.scroll_opt {
                    Some(offset) => Point::new(0.0, offset.y),
                    None => Point::new(0.0, 0.0),
                };
                let size = self.size_opt.get().unwrap_or_else(|| Size::new(0.0, 0.0));
                Rectangle::new(point, size)
            };

            // Count the children of visible directories in the background. Doing it while
            // scanning costs one directory listing per entry, which stalls remote filesystems.
            #[cfg(feature = "gvfs")]
            for item in items {
                let ItemMetadata::GvfsPath {
                    children_opt: None,
                    is_dir: true,
                    ..
                } = &item.metadata
                else {
                    continue;
                };

                // Skip items that are not visible, or have no determined rect
                match item.state.rect_opt.get() {
                    Some(rect) if rect.intersects(&visible_rect) => {}
                    _ => continue,
                }

                let Some(path) = item.path_opt().cloned() else {
                    continue;
                };

                struct ChildrenWrapper(PathBuf);
                impl Hash for ChildrenWrapper {
                    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                        self.0.hash(state);
                    }
                }

                subscriptions.push(Subscription::run_with(
                    ChildrenWrapper(path),
                    |ChildrenWrapper(path)| {
                        let path = path.clone();
                        stream::channel(
                            1,
                            move |mut output: futures::channel::mpsc::Sender<_>| async move {
                                let message = {
                                    let path = path.clone();
                                    tokio::task::spawn_blocking(move || {
                                        let children = match fs::read_dir(&path) {
                                            Ok(entries) => entries.count(),
                                            Err(err) => {
                                                log::warn!(
                                                    "failed to read directory {}: {}",
                                                    path.display(),
                                                    err
                                                );
                                                0
                                            }
                                        };
                                        Message::DirectoryChildren(path, children)
                                    })
                                    .await
                                    .unwrap()
                                };

                                if let Err(err) = output.send(message).await {
                                    log::warn!("failed to send directory children: {err}");
                                }

                                std::future::pending().await
                            },
                        )
                    },
                ));
            }

            for item in items {
                if item.thumbnail_opt.is_some() {
                    // Skip items that already have a mime type and thumbnail
                    continue;
                }

                match item.state.rect_opt.get() {
                    Some(rect) => {
                        if !rect.intersects(&visible_rect) {
                            // Skip items that are not visible
                            continue;
                        }
                    }
                    None => {
                        // Skip items with no determined rect (this should include hidden items)
                        continue;
                    }
                }

                let Some(path) = item.path_opt().cloned() else {
                    continue;
                };

                let metadata = item.metadata.clone();
                let can_thumbnail = match metadata {
                    ItemMetadata::Path { .. } => true,
                    ItemMetadata::Trash {
                        size: TrashItemSize::Bytes(_),
                        ..
                    } => true,
                    #[cfg(feature = "gvfs")]
                    ItemMetadata::GvfsPath { .. } => true,
                    _ => false,
                };
                if can_thumbnail {
                    let mime = item.mime.clone();
                    let max_jobs = jobs;
                    let max_mb = u64::from(self.thumb_config.max_mem_mb.get());
                    let max_size = u64::from(self.thumb_config.max_size_mb.get());

                    // Determine effective memory budget based on image size
                    let (effective_max_mb, effective_jobs) = if mime.type_() == mime::IMAGE {
                        match item.image_dimensions {
                            Some((width, height)) => {
                                let (_use_dedicated, eff_mb, eff_jobs) =
                                    should_use_dedicated_worker(width, height, max_mb, max_jobs);
                                (eff_mb, eff_jobs)
                            }
                            None => (max_mb, max_jobs),
                        }
                    } else {
                        (max_mb, max_jobs)
                    };

                    #[derive(Clone)]
                    struct Wrapper {
                        path: PathBuf,
                        metadata: ItemMetadata,
                        mime: mime::Mime,
                        effective_max_mb: u64,
                        effective_jobs: usize,
                        max_size: u64,
                    }

                    impl Hash for Wrapper {
                        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                            self.path.hash(state);
                        }
                    }

                    subscriptions.push(Subscription::run_with(
                        Wrapper {
                            path: path.clone(),
                            metadata,
                            mime,
                            effective_max_mb,
                            effective_jobs,
                            max_size,
                        },
                        |wrapper| {
                            let Wrapper {
                                path,
                                metadata,
                                mime,
                                effective_max_mb,
                                effective_jobs,
                                max_size,
                            } = wrapper.clone();
                            stream::channel(
                                1,
                                move |mut output: futures::channel::mpsc::Sender<_>| async move {
                                    while crate::operation::is_actively_writing_to(&path) {
                                        crate::operation::actively_writing_tick().await;
                                    }

                                    let message = {
                                        let path = path.clone();

                                        let _permit = THUMB_SEMAPHORE.acquire().await.unwrap();

                                        tokio::task::spawn_blocking(move || {
                                            let start = Instant::now();
                                            let thumbnail = ItemThumbnail::new(
                                                &path,
                                                metadata,
                                                mime,
                                                THUMBNAIL_SIZE,
                                                effective_max_mb,
                                                effective_jobs,
                                                max_size,
                                            );
                                            log::debug!(
                                                "thumbnailed {} in {:?}",
                                                path.display(),
                                                start.elapsed()
                                            );
                                            Message::Thumbnail(path, thumbnail)
                                        })
                                        .await
                                        .unwrap()
                                    };

                                    match output.send(message).await {
                                        Ok(()) => {}
                                        Err(err) => {
                                            log::warn!(
                                                "failed to send thumbnail for {}: {}",
                                                path.display(),
                                                err
                                            );
                                        }
                                    }

                                    std::future::pending().await
                                },
                            )
                        },
                    ));
                }

                if subscriptions.len() >= jobs {
                    break;
                }
            }
        }

        // Load search items incrementally, until the search is stopped
        if let Location::Search(search_location, term, show_hidden, start) = &self.location
            && !self.search_stopped
        {
            let location = self.location.clone();
            let search_location = search_location.clone();
            let term = term.clone();
            let show_hidden = *show_hidden;
            let start = *start;
            #[derive(Debug, Hash, Clone)]
            struct Wrapper {
                location: Location,
                search_location: SearchLocation,
                term: String,
                show_hidden: bool,
                start: Instant,
            }

            subscriptions.push(Subscription::run_with(
                Wrapper {
                    location: location.clone(),
                    search_location: search_location.clone(),
                    term: term.clone(),
                    show_hidden,
                    start,
                },
                |wrapper| {
                    let wrapper = wrapper.clone();
                    stream::channel(
                        2,
                        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
                            let Wrapper {
                                location,
                                search_location,
                                term,
                                show_hidden,
                                start,
                            } = wrapper;
                            // Dropping this stream (another term, a cleared search,
                            // a closed tab) stops the scan, even between results.
                            struct CancelOnDrop(Arc<atomic::AtomicBool>);
                            impl Drop for CancelOnDrop {
                                fn drop(&mut self) {
                                    self.0.store(true, atomic::Ordering::Relaxed);
                                }
                            }
                            let cancelled = Arc::new(atomic::AtomicBool::new(false));
                            let _cancel_on_drop = CancelOnDrop(cancelled.clone());
                            let (results_tx, results_rx) = mpsc::channel(65536);

                            let ready = Arc::new(SearchWake::default());
                            let last_modified_opt = Arc::new(RwLock::new(None));
                            let progress = Arc::new(SearchProgress::default());
                            output
                                .send(Message::SearchContext(
                                    location.clone(),
                                    SearchContextWrapper(Some(SearchContext {
                                        results_rx,
                                        ready: ready.clone(),
                                        last_modified_opt: last_modified_opt.clone(),
                                        progress: progress.clone(),
                                        reads_contents: SearchQuery::parse(&term)
                                            .is_some_and(|query| query.searches_contents()),
                                    })),
                                ))
                                .await
                                .unwrap();

                            let mut scan = {
                                let search_location = search_location.clone();
                                let ready = ready.clone();
                                tokio::task::spawn_blocking(move || {
                                    let outcome = scan_search(
                                        &search_location,
                                        &term,
                                        show_hidden,
                                        &cancelled,
                                        &progress,
                                        move |search_item| -> bool {
                                            // Don't send if the result is too old
                                            if let Some(last_modified) =
                                                *last_modified_opt.read().unwrap()
                                                && let SearchItem::Path(_, _, ref metadata) =
                                                    search_item
                                            {
                                                if let Ok(modified) = metadata.modified() {
                                                    if modified < last_modified {
                                                        return true;
                                                    }
                                                } else {
                                                    return true;
                                                }
                                            }

                                            match results_tx.blocking_send(search_item) {
                                                Ok(()) => {
                                                    ready.signal();
                                                    true
                                                }
                                                Err(_) => false,
                                            }
                                        },
                                    );
                                    log::info!(
                                        "searched for {:?} in {} in {:?}{}",
                                        term,
                                        search_location,
                                        start.elapsed(),
                                        if cancelled.load(atomic::Ordering::Relaxed) {
                                            " (cancelled)"
                                        } else {
                                            ""
                                        },
                                    );
                                    outcome
                                })
                            };

                            let outcome = loop {
                                match futures::future::select(
                                    &mut scan,
                                    std::pin::pin!(ready.notify.notified()),
                                )
                                .await
                                {
                                    futures::future::Either::Left((outcome, _)) => break outcome,
                                    futures::future::Either::Right(((), _)) => {
                                        if output.send(Message::SearchReady(false)).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                            };

                            match outcome {
                                Ok(outcome) if outcome != SearchOutcome::default() => {
                                    let _ = output
                                        .send(Message::SearchOutcome(location, outcome))
                                        .await;
                                }
                                Ok(_) => {}
                                Err(err) => log::warn!("search of {search_location} failed: {err}"),
                            }

                            // Send final ready
                            let _ = output.send(Message::SearchReady(true)).await;

                            std::future::pending().await
                        },
                    )
                },
            ));
        }

        if let Some(path) = self
            .edit_location
            .as_ref()
            .and_then(|x| x.location.path_opt())
            .cloned()
        {
            subscriptions.push(Subscription::run_with(
                ("tab_complete", path.clone()),
                |(_, path)| {
                    let path = path.clone();
                    stream::channel(
                        1,
                        |mut output: futures::channel::mpsc::Sender<_>| async move {
                            let message = {
                                let path = path.clone();
                                tokio::task::spawn_blocking(move || {
                                    let start = Instant::now();
                                    match tab_complete(&path) {
                                        Ok(completions) => {
                                            log::info!(
                                                "tab completed {} in {:?}",
                                                path.display(),
                                                start.elapsed()
                                            );
                                            Message::TabComplete(path.clone(), completions)
                                        }
                                        Err(err) => {
                                            log::warn!(
                                                "failed to tab complete {}: {}",
                                                path.display(),
                                                err
                                            );
                                            Message::TabComplete(path.clone(), Vec::new())
                                        }
                                    }
                                })
                                .await
                                .unwrap()
                            };

                            match output.send(message).await {
                                Ok(()) => {}
                                Err(err) => {
                                    log::warn!(
                                        "failed to send tab completion for {}: {}",
                                        path.display(),
                                        err
                                    );
                                }
                            }

                            std::future::pending().await
                        },
                    )
                },
            ));
        }

        // The list shows numbers until the names are known, however long that takes
        if let Some(uid) = self.next_user_to_name() {
            subscriptions.push(Subscription::run_with(uid, |&uid| {
                futures::stream::once(async move {
                    let name = tokio::task::spawn_blocking(move || user_name(uid))
                        .await
                        .unwrap_or_default();
                    Message::UserName(uid, name)
                })
            }));
        }

        subscriptions.extend(folder_sizes);
        subscriptions.extend(self.dir_size_subscriptions());
        Subscription::batch(subscriptions)
    }

    const fn format_time(&self, time: SystemTime) -> FormatTime<'_> {
        format_time(time, &self.date_time_formatter, &self.time_formatter)
    }

    fn on_drag(&self, rect_opt: Option<Rectangle>) -> Option<Message> {
        let rect = rect_opt?;
        // We only want to publish a drag message if the overlapped items of the drag rect change,
        // otherwise a view rebuild is triggered on every drag event.
        let changed = self.items_opt.as_ref().is_some_and(|items| {
            items.iter().any(|item| {
                let overlaps = item
                    .state
                    .rect_opt
                    .get()
                    .is_some_and(|r| r.intersects(&rect));
                overlaps != item.state.overlaps_drag_rect
            })
        });
        changed.then_some(Message::Drag(Some(rect)))
    }
}

/// The action a drop takes while `modifiers` are held: Ctrl copies and Shift moves, as in
/// other file managers. With neither, or both, the action the source and the folder agreed
/// on stands.
fn drop_action(modifiers: Modifiers) -> Option<DndAction> {
    match (modifiers.control(), modifiers.shift()) {
        (true, false) => Some(DndAction::Copy),
        (false, true) => Some(DndAction::Move),
        _ => None,
    }
}

/// The actions a folder accepts for a drop, and the one it prefers, while `modifiers` are
/// held. Without a key it prefers a move, which copies across file systems.
fn drop_actions(modifiers: Modifiers) -> (DndAction, DndAction) {
    drop_action(modifiers).map_or((DndAction::Copy | DndAction::Move, DndAction::Move), |a| {
        (a, a)
    })
}

/// What a drop with `action` does. A move asked for with a key moves to any file system;
/// otherwise a move copies across file systems, as in other file managers.
fn drop_kind(action: DndAction, by_key: bool) -> ClipboardKind {
    if action == DndAction::Move {
        ClipboardKind::Cut { is_dnd: !by_key }
    } else {
        ClipboardKind::Copy
    }
}

/// Takes files dropped on `element` into the folder at `location`, with the actions
/// `modifiers` allow, and reports when they enter and leave it.
fn drop_target<'a>(
    location: &Location,
    element: impl Into<Element<'a, Message>>,
    modifiers: Modifiers,
) -> DndDestination<'a, Message> {
    let (enter, leave, drop) = (location.clone(), location.clone(), location.clone());
    let (actions, preferred) = drop_actions(modifiers);
    DndDestination::for_data::<ClipboardPaste>(element, move |data, action| {
        drop_message(&drop, data, action)
    })
    .action(actions)
    .preferred_action(preferred)
    .on_enter(move |_, _, _| Message::DndEnter(enter.clone()))
    .on_leave(move || Message::DndLeave(leave.clone()))
}

/// What a folder at `location` reports for dropped `data`.
fn drop_message(location: &Location, data: Option<ClipboardPaste>, action: DndAction) -> Message {
    match data {
        Some(mut data) if action == DndAction::Copy || action == DndAction::Move => {
            data.kind = drop_kind(action, false);
            Message::Drop(Some((location.clone(), data)))
        }
        Some(_) => {
            log::warn!("unsupported action: {action:?}");
            Message::Drop(None)
        }
        None => Message::Drop(None),
    }
}

pub fn respond_to_scroll_direction(delta: ScrollDelta, modifiers: &Modifiers) -> Option<Message> {
    if !modifiers.control() {
        return None;
    }

    let delta_y = match delta {
        ScrollDelta::Lines { y, .. } => y,
        ScrollDelta::Pixels { y, .. } => y,
    };

    if delta_y > 0.0 {
        return Some(Message::ZoomIn);
    }

    if delta_y < 0.0 {
        return Some(Message::ZoomOut);
    }

    None
}

pub fn text_editor_class(
    theme: &cosmic::Theme,
    status: cosmic::widget::text_editor::Status,
) -> cosmic::iced::widget::text_editor::Style {
    let cosmic = theme.cosmic();
    let container = theme.current_container();

    let mut background: cosmic::iced::Color = container.component.base.into();
    background.a = 0.25;
    let selection = cosmic.accent.base.into();
    let value = cosmic.palette.neutral_9.into();
    let mut placeholder = cosmic.palette.neutral_9;
    placeholder.alpha = 0.7;
    let placeholder = placeholder.into();

    match status {
        cosmic::iced::widget::text_editor::Status::Active
        | cosmic::iced::widget::text_editor::Status::Disabled => {
            cosmic::iced::widget::text_editor::Style {
                background: background.into(),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    width: 2.0,
                    color: container.component.divider.into(),
                },
                placeholder,
                value,
                selection,
            }
        }
        cosmic::iced::widget::text_editor::Status::Hovered
        | cosmic::iced::widget::text_editor::Status::Focused { .. } => {
            cosmic::iced::widget::text_editor::Style {
                background: background.into(),
                border: cosmic::iced::Border {
                    radius: cosmic.corner_radii.radius_m.into(),
                    width: 2.0,
                    color: cosmic::iced::Color::from(cosmic.accent.base),
                },
                placeholder,
                value,
                selection,
            }
        }
    }
}

#[cfg(test)]
mod tests;
