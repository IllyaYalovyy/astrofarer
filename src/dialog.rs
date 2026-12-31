// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::cosmic::Cosmic;
use cosmic::app::{Core, Task, context_drawer};
use cosmic::cosmic_config::ConfigSet;
use cosmic::iced::core::SmolStr;
use cosmic::iced::core::text;
use cosmic::iced::core::widget::operation;
use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::keyboard::key::{Named, Physical};
use cosmic::iced::keyboard::{Event as KeyEvent, Key, Modifiers};
use cosmic::iced::platform_specific::shell::{self as iced_winit, SurfaceIdWrapper};
use cosmic::iced::widget::scrollable;
use cosmic::iced::widget::scrollable::AbsoluteOffset;
use cosmic::iced::{
    self, Alignment, Event, Length, Size, Subscription, event, mouse, stream, window,
};
use cosmic::widget::menu::key_bind::Modifier;
use cosmic::widget::menu::{Action as MenuAction, KeyBind};
use cosmic::widget::{self, Operation, segmented_button};
use cosmic::{Application, ApplicationExt, Element, cosmic_config, cosmic_theme, executor, theme};
use notify_debouncer_full::notify::{self, RecommendedWatcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache, new_debouncer};
use recently_used_xbel::update_recently_used;
use rustc_hash::FxHashMap;
use rustix::fs::Access;
use std::any::TypeId;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{self, Instant};
use std::{env, fmt, fs};

use crate::app::{
    Action, ContextPage, Message as AppMessage, PreviewKind, REPLACE_BUTTON_ID, replace_heading,
};
use crate::ask::{self, KnownPaths, PathFacts, PathKind};
use crate::config::{
    Config, DialogConfig, Favorite, State, TIME_CONFIG_ID, ThumbCfg, TimeConfig, TypeToSearch,
};
use crate::folder_watch::FolderWatch;
use crate::item::{Item, folder_icon_symbolic};
use crate::key_bind::key_binds;
use crate::localize::LANGUAGE_SORTER;
use crate::location::{Location, SearchLocation};
use crate::modal_keys::{behind_message, modal_keys};
use crate::mounter::{
    MOUNTERS, MounterItem, MounterItems, MounterKey, MounterMessage, take_mounted_at,
};
use crate::name_check::{NameCheck, NameHolder, NameLookup, TypedName};
use crate::path_bar::Places;
use crate::tab::{self, Chosen, HeadingOptions, Tab};
use crate::type_filter::TypeFilter;
use crate::visit::{Purpose, Target};
use crate::zoom::{zoom_in_view, zoom_out_view, zoom_to_default};
use crate::{fl, home_dir, menu};

pub(crate) const DIALOG_APP_ID: &str = "io.github.IllyaYalovyy.AstrofarerDialog";

#[derive(Clone, Debug)]
pub struct DialogMessage(cosmic::Action<Message>);

#[derive(Clone, Debug)]
pub enum DialogResult {
    Cancel,
    Open(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
pub enum DialogKind {
    OpenFile,
    OpenFolder,
    OpenMultipleFiles,
    OpenMultipleFolders,
    SaveFile { filename: String },
}

impl DialogKind {
    pub fn title(&self) -> String {
        match self {
            Self::OpenFile => fl!("open-file"),
            Self::OpenFolder => fl!("open-folder"),
            Self::OpenMultipleFiles => fl!("open-multiple-files"),
            Self::OpenMultipleFolders => fl!("open-multiple-folders"),
            Self::SaveFile { .. } => fl!("save-file"),
        }
    }

    pub fn accept_label(&self) -> String {
        match self {
            Self::SaveFile { .. } => fl!("save"),
            _ => fl!("open"),
        }
    }

    pub const fn is_dir(&self) -> bool {
        matches!(self, Self::OpenFolder | Self::OpenMultipleFolders)
    }

    pub const fn multiple(&self) -> bool {
        matches!(self, Self::OpenMultipleFiles | Self::OpenMultipleFolders)
    }

    pub const fn save(&self) -> bool {
        matches!(self, Self::SaveFile { .. })
    }
}

#[derive(Clone, Debug)]
pub struct DialogChoiceOption {
    pub id: String,
    pub label: String,
}

impl AsRef<str> for DialogChoiceOption {
    fn as_ref(&self) -> &str {
        &self.label
    }
}

#[derive(Clone, Debug)]
pub enum DialogChoice {
    CheckBox {
        id: String,
        label: String,
        value: bool,
    },
    ComboBox {
        id: String,
        label: String,
        options: Vec<DialogChoiceOption>,
        selected: Option<usize>,
    },
}

#[derive(Clone, Debug)]
pub enum DialogFilterPattern {
    Glob(String),
    Mime(String),
}

#[derive(Clone, Debug)]
pub struct DialogFilter {
    pub label: String,
    pub patterns: Vec<DialogFilterPattern>,
}

impl AsRef<str> for DialogFilter {
    fn as_ref(&self) -> &str {
        &self.label
    }
}

#[derive(Clone, Debug)]
pub struct DialogLabelSpan {
    pub text: String,
    pub underline: bool,
}

#[derive(Clone, Debug)]
pub struct DialogLabel {
    pub spans: Vec<DialogLabelSpan>,
    pub key_bind_opt: Option<KeyBind>,
}

impl<T: AsRef<str>> From<T> for DialogLabel {
    fn from(text: T) -> Self {
        let mut spans = Vec::<DialogLabelSpan>::new();
        let mut key_bind_opt = None;
        let mut next_underline = false;
        for c in text.as_ref().chars() {
            let underline = next_underline;
            next_underline = false;

            if c == '_' && !underline {
                next_underline = true;
                continue;
            }

            if underline && key_bind_opt.is_none() {
                key_bind_opt = Some(KeyBind {
                    modifiers: vec![Modifier::Alt],
                    key: Key::Character(c.to_lowercase().to_string().into()),
                });
            }

            if let Some(span) = spans.last_mut()
                && underline == span.underline
            {
                span.text.push(c);
                continue;
            }

            spans.push(DialogLabelSpan {
                text: String::from(c),
                underline,
            });
        }

        Self {
            spans,
            key_bind_opt,
        }
    }
}

impl<'a, M: Clone + 'static> From<&'a DialogLabel> for Element<'a, M> {
    fn from(label: &'a DialogLabel) -> Self {
        let mut iced_spans: Vec<cosmic::iced::core::text::Span<'_, ()>> =
            Vec::with_capacity(label.spans.len());
        for span in &label.spans {
            iced_spans.push(cosmic::iced::widget::span(&span.text).underline(span.underline));
        }
        cosmic::iced::widget::rich_text(iced_spans).into()
    }
}

pub struct DialogSettings {
    app_id: String,
    kind: DialogKind,
    path_opt: Option<PathBuf>,
}

impl DialogSettings {
    pub fn new() -> Self {
        Default::default()
    }

    pub fn app_id(mut self, app_id: String) -> Self {
        self.app_id = app_id;
        self
    }

    pub fn kind(mut self, kind: DialogKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn path(mut self, path: PathBuf) -> Self {
        self.path_opt = Some(path);
        self
    }
}

impl Default for DialogSettings {
    fn default() -> Self {
        Self {
            app_id: App::APP_ID.to_string(),
            kind: DialogKind::OpenFile,
            path_opt: None,
        }
    }
}

pub struct Dialog<M> {
    cosmic: Cosmic<App>,
    mapper: fn(DialogMessage) -> M,
    on_result: Box<dyn Fn(DialogResult) -> M>,
}

impl<M: Send + 'static> Dialog<M> {
    pub fn new(
        dialog_settings: DialogSettings,
        mapper: fn(DialogMessage) -> M,
        on_result: impl Fn(DialogResult) -> M + 'static,
    ) -> (Self, Task<M>) {
        crate::localize::localize();

        let (config_handler, config) = Config::load();
        let (state_handler, state) = State::load();

        let mut settings = window::Settings {
            decorations: false,
            exit_on_close_request: false,
            min_size: Some(Size::new(360.0, 180.0)),
            resizable: true,
            size: Size::new(1024.0, 640.0),
            transparent: true,
            ..Default::default()
        };

        #[cfg(target_os = "linux")]
        {
            settings.platform_specific.application_id = dialog_settings.app_id;
        }

        let (window_id, window_command) = window::open(settings);

        let mut core = Core::default();
        core.set_main_window_id(Some(window_id));
        let flags = Flags {
            kind: dialog_settings.kind,
            path_opt: dialog_settings.path_opt,
            window_id,
            config_handler,
            config,
            state_handler,
            state,
        };

        let (cosmic, cosmic_command) = Cosmic::<App>::init((core, flags));
        (
            Self {
                cosmic,
                mapper,
                on_result: Box::new(on_result),
            },
            Task::batch([
                window_command.map(|_id| cosmic::action::none()),
                cosmic_command
                    .map(DialogMessage)
                    .map(move |message| cosmic::action::app(mapper(message))),
            ]),
        )
    }

    pub fn set_title(&mut self, title: impl Into<String>) -> Task<M> {
        let mapper = self.mapper;
        self.cosmic.app.title = title.into();
        self.cosmic
            .app
            .update_title()
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)))
    }

    pub fn set_accept_label(&mut self, accept_label: impl AsRef<str>) {
        self.cosmic.app.accept_label = DialogLabel::from(accept_label);
    }

    pub fn choices(&self) -> &[DialogChoice] {
        &self.cosmic.app.choices
    }

    pub fn set_choices(&mut self, choices: impl Into<Vec<DialogChoice>>) {
        self.cosmic.app.choices = choices.into();
    }

    pub fn filters(&self) -> (&[DialogFilter], Option<usize>) {
        (&self.cosmic.app.filters, self.cosmic.app.filter_selected)
    }

    pub fn set_filters(
        &mut self,
        filters: impl Into<Vec<DialogFilter>>,
        filter_selected: Option<usize>,
    ) -> Task<M> {
        let mapper = self.mapper;
        self.cosmic.app.filters = filters.into();
        self.cosmic.app.filter_selected = filter_selected;
        self.cosmic
            .app
            .apply_filter()
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)))
    }

    pub fn subscription(&self) -> Subscription<M> {
        self.cosmic
            .subscription()
            .map(DialogMessage)
            .with(self.mapper)
            .map(|(mapper, message)| mapper(message))
    }

    pub fn update(&mut self, message: DialogMessage) -> Task<M> {
        let mapper = self.mapper;
        let command = self
            .cosmic
            .update(message.0)
            .map(DialogMessage)
            .map(move |message| cosmic::action::app(mapper(message)));
        if let Some(result) = self.cosmic.app.result_opt.take() {
            #[cfg(feature = "wayland")]
            if !self.cosmic.surface_views.is_empty() {
                log::debug!("waiting for surfaces to close...");
                let mut tasks = Vec::new();
                for id in self.cosmic.surface_views.iter() {
                    match id.1.1 {
                        SurfaceIdWrapper::Window(id) => {
                            tasks.push(window::close::<M>(id).discard());
                        }
                        SurfaceIdWrapper::LayerSurface(id) => {
                            tasks.push(iced_winit::wayland::commands::layer_surface::destroy_layer_surface::<M>(id).discard());
                        }
                        SurfaceIdWrapper::Popup(id) => {
                            tasks.push(
                                iced_winit::wayland::commands::popup::destroy_popup::<M>(id)
                                    .discard(),
                            );
                        }
                        SurfaceIdWrapper::Subsurface(id) => {
                            tasks.push(
                                iced_winit::wayland::commands::subsurface::destroy_subsurface::<M>(
                                    id,
                                )
                                .discard(),
                            );
                        }
                        _ => {}
                    }
                }
                let on_result_message = (self.on_result)(result);

                tasks.push(Task::future(async move {
                    cosmic::action::app(on_result_message)
                }));
                tasks.push(command);
                return Task::batch(tasks);
            }
            let on_result_message = (self.on_result)(result);

            Task::batch([
                command,
                Task::future(async move { cosmic::action::app(on_result_message) }),
            ])
        } else {
            command
        }
    }

    pub fn view(&self, window_id: window::Id) -> Element<'_, M> {
        self.cosmic
            .view(window_id)
            .map(DialogMessage)
            .map(self.mapper)
    }

    pub const fn window_id(&self) -> window::Id {
        self.cosmic.app.flags.window_id
    }

    #[cfg(feature = "wayland")]
    pub fn contains_surface(&self, id: &window::Id) -> bool {
        self.cosmic.surface_views.contains_key(id)
    }
}

#[derive(Clone, Debug)]
enum DialogPage {
    NewFolder { parent: PathBuf, name: String },
    Replace { path: PathBuf },
}

#[derive(Clone, Debug)]
struct Flags {
    kind: DialogKind,
    path_opt: Option<PathBuf>,
    window_id: window::Id,
    #[allow(dead_code)]
    config_handler: Option<cosmic_config::Config>,
    config: Config,
    state_handler: Option<cosmic_config::Config>,
    state: State,
}

/// Messages that are used specifically by our [`App`].
#[derive(Clone, Debug)]
enum Message {
    None,
    Cancel,
    Choice(usize, usize),
    Config(Config),
    DialogCancel,
    DialogComplete,
    DialogUpdate(DialogPage),
    Escape,
    /// A key that no widget of the open question took
    DialogKey(Modifiers, Key),
    Filename(String),
    Filter(usize),
    Key(Modifiers, Key, Physical, Option<SmolStr>),
    ModifiersChanged(Modifiers),
    MounterItems(MounterKey, MounterItems),
    Mouse(window::Id, mouse::Button),
    NewFolder,
    /// What has the path that is typed in a dialog
    NameLookedUp(PathBuf, NameHolder),
    /// What the drive says about a favorite
    NavPathFacts(PathBuf, PathFacts),
    NotifyEvents(Vec<DebouncedEvent>),
    NotifyWatcher(WatcherWrapper),
    Open,
    /// Open, once it is known what the chosen items are
    OpenChosen(Chosen),
    /// Use the chosen item for the name to save as, once it is known what it is
    PickChosen(Chosen),
    OpenItemLocation,
    Preview,
    Save,
    /// Save to this path, which leads to this
    SaveTo(PathBuf, PathKind),
    ScrollTab(i16),
    SearchActivate,
    SearchClear,
    SearchInput(String),
    Surface(cosmic::surface::Action<Message>),
    #[allow(clippy::enum_variant_names)]
    TabMessage(tab::Message),
    TabRescan(Location, Option<Box<Item>>, Vec<Item>, Option<Vec<PathBuf>>),
    TabView(tab::View),
    /// Whether new folders can be created in this folder
    WritableFolder(PathBuf, bool),
    TimeConfigChange(TimeConfig),
    ToggleFoldersFirst,
    ToggleShowHidden,
    ZoomDefault,
    ZoomIn,
    ZoomOut,
}

impl From<AppMessage> for Message {
    fn from(app_message: AppMessage) -> Self {
        match app_message {
            AppMessage::None => Self::None,
            AppMessage::OpenItemLocation(_) => Self::OpenItemLocation,
            AppMessage::Preview => Self::Preview,
            AppMessage::SearchActivate => Self::SearchActivate,
            AppMessage::ScrollTab(_entity, scroll_speed) => Self::ScrollTab(scroll_speed),
            AppMessage::TabMessage(_entity_opt, tab_message) => Self::TabMessage(tab_message),
            AppMessage::TabView(_entity_opt, view) => Self::TabView(view),
            AppMessage::ToggleFoldersFirst => Self::ToggleFoldersFirst,
            AppMessage::ToggleShowHidden => Self::ToggleShowHidden,
            AppMessage::ZoomDefault(_entity_opt) => Self::ZoomDefault,
            AppMessage::ZoomIn(_entity_opt) => Self::ZoomIn,
            AppMessage::ZoomOut(_entity_opt) => Self::ZoomOut,
            AppMessage::NewItem(_entity_opt, true) => Self::NewFolder,
            AppMessage::Surface(action) => Self::Surface(action.map(Self::from)),
            unsupported => {
                log::warn!("{unsupported:?} not supported in dialog mode");
                Self::None
            }
        }
    }
}

pub struct MounterData(MounterKey, MounterItem);

struct WatcherWrapper {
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

/// The [`App`] stores application-specific state.
struct App {
    core: Core,
    flags: Flags,
    title: String,
    accept_label: DialogLabel,
    choices: Vec<DialogChoice>,
    context_page: ContextPage,
    dialog_pages: VecDeque<DialogPage>,
    dialog_text_input: widget::Id,
    filters: Vec<DialogFilter>,
    filter_selected: Option<usize>,
    filename_id: widget::Id,
    modifiers: Modifiers,
    mounter_items: FxHashMap<MounterKey, MounterItems>,
    nav_model: segmented_button::SingleSelectModel,
    /// The file whose name is in the name field, and where it was clicked. Unset once the
    /// name is typed.
    picked: Option<(Location, PathBuf)>,
    result_opt: Option<DialogResult>,
    search_id: widget::Id,
    tab: Tab,
    key_binds: HashMap<KeyBind, Action>,
    watcher_opt: Option<FolderWatch>,
    /// What the paths in the sidebar lead to
    nav_paths: KnownPaths,
    name_lookup: NameLookup,
    /// The folder shown, if new folders can be created in it
    writable_folder: Option<PathBuf>,
    auto_scroll_speed: Option<i16>,
    type_select_prefix: String,
    type_select_last_key: Option<Instant>,
}

/// Whether the current user may create entries in the folder `path`.
fn is_writable_dir(path: &Path) -> bool {
    path.is_dir() && crate::can_access(path, Access::WRITE_OK | Access::EXEC_OK)
}

impl App {
    /// The folder a new folder can be created in, if the chooser shows a writable one.
    /// The question drawn over the chooser. The gallery is drawn in its place.
    fn shown_message(&self) -> Option<&DialogPage> {
        if self.tab.gallery {
            return None;
        }
        self.dialog_pages.front()
    }

    fn new_folder_parent(&self) -> Option<&PathBuf> {
        self.tab
            .location
            .path_opt()
            .filter(|path| self.writable_folder.as_ref() == Some(path))
    }

    /// Puts the name of the file at `path` into the name field and saves there from now on.
    fn pick(&mut self, path: PathBuf) {
        if let DialogKind::SaveFile { filename } = &mut self.flags.kind
            && let Some(name) = path.file_name()
        {
            *filename = name.to_string_lossy().into_owned();
            self.picked = Some((self.tab.location.clone(), path));
        }
    }

    /// Picks the chosen item, if it is a file.
    fn pick_chosen(&mut self, mut chosen: Chosen) {
        if let Some(path) = chosen.paths.pop()
            && !chosen.is_folder(&path)
        {
            self.pick(path);
        }
    }

    /// Where Save saves to: the file picked in the list shown, or else the name in the name
    /// field in the folder shown or searched.
    fn save_path(&self) -> Option<PathBuf> {
        let DialogKind::SaveFile { filename } = &self.flags.kind else {
            return None;
        };
        if filename.is_empty() {
            return None;
        }
        if let Some((location, path)) = &self.picked
            && (*location == self.tab.location || location.is_same_search_scope(&self.tab.location))
        {
            return Some(path.clone());
        }
        Some(self.tab.location.path_opt()?.join(filename))
    }

    /// Shows the folder of the first of `paths` with those of them selected that are in it.
    /// In a Save dialog the first one is also picked, if it is a file.
    fn show_in_folder(&mut self, paths: &[PathBuf], compact_history: bool) -> Task<Message> {
        let Some(parent) = paths.first().and_then(|path| path.parent()) else {
            return Task::none();
        };
        let files = paths
            .iter()
            .filter(|path| path.parent() == Some(parent))
            .cloned()
            .collect();
        let purpose = Purpose::ShowFiles {
            files,
            compact_history,
        };
        let folder = Target::Location(Location::Path(parent.to_path_buf()));
        let visit = self.tab.visit(folder, purpose).into_iter();
        Task::batch(visit.map(|command| self.run_tab_command(command)))
    }

    /// Answers a click on a sidebar entry that is not a folder: a pinned file, or nothing any
    /// more. An Open dialog does not return a type it was not asked for, which `admitted` tells.
    fn choose_pinned(&mut self, path: PathBuf, kind: PathKind, admitted: bool) -> Task<Message> {
        if self.flags.kind.is_dir() || kind == PathKind::Missing {
            return Task::none();
        }
        if self.flags.kind.save() {
            return self.show_in_folder(&[path], true);
        }
        if !admitted {
            return Task::none();
        }
        self.remember_recent(&path);
        self.finish(vec![path])
    }

    /// Hands the chosen items to the application, or goes into a folder if it asks for files.
    fn open_chosen(&mut self, chosen: Chosen) -> Task<Message> {
        for path in &chosen.paths {
            self.remember_recent(path);
        }

        // Ensure selection is allowed
        //TODO: improve tab logic so this doesn't block the open button so often
        for path in &chosen.paths {
            let path_is_dir = chosen.is_folder(path);
            if path_is_dir != self.flags.kind.is_dir() {
                if path_is_dir && chosen.paths.len() == 1 {
                    // If the only selected item is a directory and we are selecting files, cd to it
                    let message =
                        Message::TabMessage(tab::Message::Location(Location::Path(path.clone())));
                    return self.update(message);
                }

                // Otherwise, this is not a legal selection
                return Task::none();
            }
        }

        // If there are proper matching items, return them
        if !chosen.paths.is_empty() {
            return self.finish(chosen.paths);
        }

        // If we are in directory mode, return the current directory
        if self.flags.kind.is_dir()
            && let Location::Path(tab_path) = &self.tab.location
        {
            return self.finish(vec![tab_path.clone()]);
        }
        Task::none()
    }

    /// Shows only what the selected filter admits, in the folder or in the search.
    fn apply_filter(&mut self) -> Task<Message> {
        let filter = self
            .filter_selected
            .and_then(|filter_i| self.filters.get(filter_i))
            .map(|filter| Arc::new(TypeFilter::new(&filter.patterns)));
        self.tab.set_type_filter(filter);
        self.rescan_tab(None)
    }

    fn remember_recent(&self, path: &PathBuf) {
        if self.flags.config.show_recents {
            let _ = update_recently_used(
                path,
                Self::APP_ID.to_string(),
                "astrofarer".to_string(),
                None,
            );
        }
    }

    /// Hands `paths` to the application and closes the dialog.
    fn finish(&mut self, paths: Vec<PathBuf>) -> Task<Message> {
        self.result_opt = Some(DialogResult::Open(paths));
        window::close(self.flags.window_id)
    }

    fn button_view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing {
            space_xxxs,
            space_xxs,
            space_xs,
            space_s,
            space_l,
            ..
        } = theme::spacing();
        let is_condensed = self.core().is_condensed();

        let mut col = widget::column::with_capacity(2).spacing(space_xxs);
        if let DialogKind::SaveFile { filename } = &self.flags.kind {
            col = col.push(
                widget::text_input("", filename)
                    .id(self.filename_id.clone())
                    .double_click_select_delimiter('.')
                    .on_input(Message::Filename)
                    .on_submit(|_| Message::Save),
            );
        }

        let mut row = widget::row::with_capacity(
            usize::from(!self.filters.is_empty())
                + self.choices.len() * 2
                + if is_condensed { 0 } else { 3 },
        )
        .align_y(Alignment::Center)
        .spacing(space_xxs);
        if !self.filters.is_empty() {
            row = row.push(widget::dropdown(
                &self.filters,
                self.filter_selected,
                Message::Filter,
            ));
        }
        for (choice_i, choice) in self.choices.iter().enumerate() {
            match choice {
                DialogChoice::CheckBox { label, value, .. } => {
                    row = row.push(
                        widget::checkbox(*value)
                            .label(label)
                            .on_toggle(move |checked| {
                                Message::Choice(choice_i, usize::from(checked))
                            }),
                    );
                }
                DialogChoice::ComboBox {
                    label,
                    options,
                    selected,
                    ..
                } => {
                    row = row.push(widget::text::heading(label));
                    row = row.push(widget::dropdown(options, *selected, move |option_i| {
                        Message::Choice(choice_i, option_i)
                    }));
                }
            }
        }

        if is_condensed {
            col = col.push(row);
            row = widget::row::with_capacity(3)
                .align_y(Alignment::Center)
                .spacing(space_xxs);
        }
        row = row.push(widget::space::horizontal());
        row = row.push(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        let mut has_selected = false;
        if let Some(items) = self.tab.items_opt() {
            for item in items {
                if item.state.selected {
                    has_selected = true;
                    break;
                }
            }
        }
        row = row.push(
            widget::button::custom(
                widget::row::with_children([Element::from(&self.accept_label)])
                    .padding([0, space_s])
                    .width(Length::Shrink)
                    .height(space_l)
                    .spacing(space_xxxs)
                    .align_y(Alignment::Center)
            )
            .padding(0)
            .on_press_maybe(if self.flags.kind.save() {
                if let DialogKind::SaveFile { filename } = &self.flags.kind {
                    (!filename.is_empty()).then_some(Message::Save)
                } else {
                    None
                }
            } else if has_selected || self.flags.kind.is_dir() {
                Some(Message::Open)
            } else {
                None
            })
            .class(widget::button::ButtonClass::Suggested)
            /*TODO: a11y feature: .label(&self.accept_label.text)*/
        );

        col = col.push(row);

        widget::layer_container(col)
            .layer(cosmic_theme::Layer::Primary)
            .padding([8, space_xs])
            .into()
    }

    fn preview<'a>(&'a self, kind: &'a PreviewKind) -> Element<'a, tab::Message> {
        let military_time = self.tab.config.military_time;
        widget::column::with_children(self.tab.preview(kind, None, military_time)).into()
    }

    fn rescan_tab(&self, selection_paths: Option<Vec<PathBuf>>) -> Task<Message> {
        let location = self.tab.location.clone();
        let icon_sizes = self.tab.config.icon_sizes;
        let mounter_items = self.mounter_items.clone();
        let watched = self.watcher_opt.as_ref().map(FolderWatch::ready);
        let writable = location
            .path_opt()
            .cloned()
            .map_or_else(Task::none, |path| {
                ask::ask(
                    move || {
                        let writable = is_writable_dir(&path);
                        (path, writable)
                    },
                    |(path, writable)| cosmic::action::app(Message::WritableFolder(path, writable)),
                )
            });
        let scan = Task::future(async move {
            if let Some(watched) = watched {
                watched.await;
            }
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
        Task::batch([writable, scan])
    }

    fn search_get(&self) -> Option<&str> {
        match &self.tab.location {
            Location::Search(_, term, ..) => Some(term),
            _ => None,
        }
    }

    fn search_set(&mut self, term_opt: Option<String>) -> Task<Message> {
        let location_opt = match term_opt {
            Some(term) => {
                let search_location = if let Some(path) = self.tab.location.path_opt() {
                    Some(SearchLocation::Path(path.clone()))
                } else if self.tab.location.is_recents() {
                    Some(SearchLocation::Recents)
                } else if self.tab.location.is_trash() {
                    Some(SearchLocation::Trash)
                } else {
                    None
                };

                search_location.map(|search_location| {
                    (
                        Location::Search(
                            search_location,
                            term,
                            self.tab.config.show_hidden,
                            Instant::now(),
                        ),
                        true,
                    )
                })
            }
            None => match &self.tab.location {
                Location::Search(search_location, ..) => match search_location {
                    SearchLocation::Path(path) => Some((Location::Path(path.clone()), false)),
                    SearchLocation::Recents => Some((Location::Recents, false)),
                    SearchLocation::Trash => Some((Location::Trash, false)),
                },
                _ => None,
            },
        };
        if let Some((location, focus_search)) = location_opt {
            let refined = self.tab.location.is_refined_by(&location);
            self.tab.change_location(&location, None);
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
                self.rescan_tab(None),
                if focus_search {
                    widget::text_input::focus(self.search_id.clone())
                } else {
                    Task::none()
                },
            ]);
        }
        Task::none()
    }

    fn update_config(&mut self) -> Task<Message> {
        crate::scan::set_index_memory(self.flags.config.search_memory_mb);
        crate::scan::set_use_desktop_index(self.flags.config.use_desktop_index);
        crate::tab::set_search_contents(self.flags.config.search_contents);
        self.core.window.show_context = self.flags.config.dialog.show_details;
        let config = self.flags.config.dialog_tab();
        self.tab.config.view = config.view;
        Task::batch([
            self.update_nav_model(),
            self.update(Message::TabMessage(tab::Message::Config(config))),
        ])
    }

    fn with_dialog_config<F: Fn(&mut DialogConfig)>(&mut self, f: F) -> Task<Message> {
        let mut dialog = self.flags.config.dialog;
        f(&mut dialog);
        if dialog == self.flags.config.dialog {
            Task::none()
        } else {
            if let Some(config_handler) = &self.flags.config_handler {
                match self.flags.config.set_dialog(config_handler, dialog) {
                    Ok(_) => {}
                    Err(err) => {
                        log::warn!("failed to save config \"dialog\": {err}");
                    }
                }
            } else {
                self.flags.config.dialog = dialog;
                log::warn!("failed to save config \"dialog\": no config handler",);
            }
            self.update_config()
        }
    }

    fn activate_nav_model_location(&mut self, location: &Location) {
        let nav_bar_id = self.nav_model.iter().find(|&id| {
            self.nav_model
                .data::<Location>(id)
                .is_some_and(|l| l == location)
        });

        if let Some(id) = nav_bar_id {
            self.nav_model.activate(id);
        } else {
            let active = self.nav_model.active();
            segmented_button::Selectable::deactivate(&mut self.nav_model, active);
        }
    }

    /// The icon of a favorite.
    fn nav_path_icon(&self, path: &PathBuf) -> widget::icon::Icon {
        let handle = if self.nav_paths.kind(path).is_folder() {
            folder_icon_symbolic(path, 16)
        } else {
            widget::icon::from_name("text-x-generic-symbolic")
                .size(16)
                .handle()
        };
        widget::icon::icon(handle).size(16)
    }

    /// Asks what the name typed in the dialog shown takes, if there is one.
    fn look_up_name(&mut self) -> Task<Message> {
        let path = match self.dialog_pages.front() {
            Some(DialogPage::NewFolder { parent, name }) => {
                let own = None;
                let extension = "";
                TypedName {
                    parent,
                    name,
                    extension,
                    own,
                }
                .path()
            }
            _ => None,
        };
        ask_name_holder(self.name_lookup.turn_to(path))
    }

    fn update_nav_model(&mut self) -> Task<Message> {
        let mut nav_model = segmented_button::ModelBuilder::default();

        if self.flags.config.show_recents {
            nav_model = nav_model.insert(|b| {
                b.text(fl!("recents"))
                    .icon(widget::icon::from_name("document-open-recent-symbolic"))
                    .data(Location::Recents)
            });
        }

        let mut nav_items = Vec::new();
        for (key, items) in &self.mounter_items {
            nav_items.extend(items.iter().map(|item| (*key, item)));
        }

        for favorite in &self.flags.config.favorites {
            if let Some(path) = favorite.path_opt() {
                let Some(name) = favorite.display_name() else {
                    continue;
                };
                take_mounted_at(&mut nav_items, &path);
                let icon = self.nav_path_icon(&path);
                nav_model = nav_model.insert(move |b| {
                    b.text(name.clone())
                        .icon(icon)
                        .data(Location::Path(path.clone()))
                });
            }
        }

        // Sort by name lexically
        nav_items.sort_unstable_by(|a, b| LANGUAGE_SORTER.compare(&a.1.name(), &b.1.name()));
        // Add items to nav model
        for (i, (key, item)) in nav_items.into_iter().enumerate() {
            nav_model = nav_model.insert(|mut b| {
                b = b.text(item.name()).data(MounterData(key, item.clone()));
                if let Some(path) = item.path() {
                    b = b.data(Location::Path(path));
                }
                if let Some(icon) = item.icon(true) {
                    b = b.icon(widget::icon::icon(icon).size(16));
                }
                if item.is_mounted() {
                    b = b.closable();
                }
                if i == 0 {
                    b = b.divider_above();
                }
                b
            });
        }

        self.nav_model = nav_model.build();
        self.tab.set_places(&Arc::new(Places::new(
            &self.flags.config.favorites,
            self.mounter_items.values().flatten(),
        )));

        self.activate_nav_model_location(&self.tab.location.clone());
        let favorites = self.flags.config.favorites.iter();
        self.nav_paths
            .look_up(favorites.filter_map(Favorite::path_opt), |path, facts| {
                cosmic::action::app(Message::NavPathFacts(path, facts))
            })
    }

    fn update_title(&mut self) -> Task<Message> {
        self.set_header_title(self.title.clone());
        self.set_window_title(self.title.clone(), self.flags.window_id)
    }

    fn update_watcher(&mut self) -> Task<Message> {
        if let Some(watcher) = &mut self.watcher_opt {
            let shown = self.tab.watched_folder().into_iter();
            let watched = shown.chain(self.tab.dir_size_watch_paths());
            watcher.watch(watched.cloned().collect());
        }
        Task::none()
    }

    /// Runs the task that a method of the tab gave.
    fn run_tab_command(&self, command: tab::Command) -> Task<Message> {
        match command {
            tab::Command::Iced(task) => task
                .0
                .map(|message| cosmic::action::app(Message::TabMessage(message))),
            _ => Task::none(),
        }
    }
}

fn ask_name_holder(path: Option<PathBuf>) -> Task<Message> {
    NameHolder::look_up(path, |path, holder| {
        cosmic::action::app(Message::NameLookedUp(path, holder))
    })
}

/// Implement [`Application`] to integrate with COSMIC.
impl Application for App {
    /// Default async executor to use with the app.
    type Executor = executor::Default;

    /// Argument received
    type Flags = Flags;

    /// Message type specific to our [`App`].
    type Message = Message;

    /// The unique application ID to supply to the window manager.
    const APP_ID: &'static str = DIALOG_APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Creates the application, and optionally emits command on initialize.
    fn init(mut core: Core, flags: Self::Flags) -> (Self, Task<Message>) {
        core.window.context_is_overlay = false;
        core.window.show_close = false;
        core.window.show_maximize = false;
        core.window.show_minimize = false;

        crate::scan::set_index_memory(flags.config.search_memory_mb);
        crate::scan::set_use_desktop_index(flags.config.use_desktop_index);
        crate::tab::set_search_contents(flags.config.search_contents);
        let title = flags.kind.title();
        let accept_label = flags.kind.accept_label();

        let fallback = Location::Path(env::current_dir().unwrap_or_else(|_| home_dir()));
        let location = flags
            .path_opt
            .clone()
            .map_or_else(|| fallback.clone(), Location::Path);

        let mut tab = Tab::new(
            location.clone(),
            flags.config.dialog_tab(),
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.mode = tab::Mode::Dialog(flags.kind.clone());
        (tab.sort_name, tab.sort_direction) = flags.state.dialog_sort_name;

        let key_binds = key_binds(&tab.mode);

        let mut mounter_items = FxHashMap::default();
        for (&key, mounter) in MOUNTERS.iter() {
            if let Some(items) = mounter.items(tab.config.icon_sizes) {
                mounter_items.insert(key, items);
            }
        }

        let mut app = Self {
            core,
            flags,
            title,
            accept_label: DialogLabel::from(accept_label),
            choices: Vec::new(),
            context_page: ContextPage::Preview(None, PreviewKind::Selected),
            dialog_pages: VecDeque::new(),
            dialog_text_input: widget::Id::new("Dialog Text Input"),
            filters: Vec::new(),
            filter_selected: None,
            filename_id: widget::Id::new("Dialog Filename"),
            modifiers: Modifiers::empty(),
            mounter_items,
            nav_model: segmented_button::ModelBuilder::default().build(),
            picked: None,
            result_opt: None,
            search_id: widget::Id::new("Dialog File Search"),
            tab,
            key_binds,
            watcher_opt: None,
            nav_paths: KnownPaths::default(),
            name_lookup: NameLookup::default(),
            writable_folder: None,
            auto_scroll_speed: None,
            type_select_prefix: String::new(),
            type_select_last_key: None,
        };

        let commands = Task::batch([
            app.update_config(),
            app.update_title(),
            app.update(Message::TabMessage(tab::Message::ShowInNewTab {
                location,
                select: None,
                fallback: Some(fallback),
            })),
        ]);

        (app, commands)
    }

    fn context_drawer(&self) -> Option<context_drawer::ContextDrawer<'_, Message>> {
        if !self.core.window.show_context {
            return None;
        }

        match &self.context_page {
            ContextPage::Preview(_, kind) => {
                let actions = self
                    .tab
                    .items_opt()
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|item| item.state.selected)
                            .map(|item| item.preview_actions().map(Message::TabMessage))
                    })
                    .unwrap_or_else(|| widget::space::horizontal().into());
                Some(
                    context_drawer::context_drawer(
                        self.preview(kind).map(Message::TabMessage),
                        Message::Preview,
                    )
                    .actions(actions),
                )
            }
            _ => None,
        }
    }

    fn dialog(&self) -> Option<Element<'_, Message>> {
        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        if self.tab.gallery {
            return Some(
                widget::column::with_children([
                    self.tab.gallery_view().map(Message::TabMessage),
                    // Draw button row as part of the overlay
                    widget::container(self.button_view())
                        .width(Length::Fill)
                        .padding(space_xxs)
                        .class(theme::Container::WindowBackground)
                        .into(),
                ])
                .into(),
            );
        }

        let dialog_page = self.shown_message()?;

        let dialog = match dialog_page {
            DialogPage::NewFolder { parent, name } => {
                let mut dialog = widget::dialog().title(fl!("create-new-folder"));

                let name_check = NameCheck::of(name, self.name_lookup.holder());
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
                            widget::text::body(fl!("folder-name")).into(),
                            widget::text_input("", name.as_str())
                                .id(self.dialog_text_input.clone())
                                .on_input(move |name| {
                                    Message::DialogUpdate(DialogPage::NewFolder {
                                        parent: parent.clone(),
                                        name,
                                    })
                                })
                                .on_submit_maybe(complete_maybe.map(|maybe| move |_| maybe.clone()))
                                .into(),
                        ])
                        .spacing(space_xxs),
                    )
            }
            DialogPage::Replace { path } => {
                let filename = path.file_name().unwrap_or_default().to_string_lossy();
                let folder = path.parent().unwrap_or(path).display().to_string();
                widget::dialog()
                    .icon(widget::icon::from_name("dialog-question").size(64))
                    .control(replace_heading(&filename, fl!("replace-warning")))
                    .control(
                        widget::text::body(fl!("item-folder", path = folder))
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .primary_action(
                        widget::button::suggested(fl!("replace"))
                            .on_press(Message::DialogComplete)
                            .id(REPLACE_BUTTON_ID.clone()),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::DialogCancel),
                    )
            }
        };

        let dialog: Element<'_, Message> = dialog.into();
        let dialog = match dialog_page {
            // A long name can make this question taller than the window
            DialogPage::Replace { .. } => widget::scrollable(dialog).into(),
            _ => dialog,
        };
        Some(modal_keys(dialog, |modifiers, key, _| {
            Message::DialogKey(modifiers, key)
        }))
    }

    fn footer(&self) -> Option<Element<'_, Message>> {
        Some(self.button_view())
    }

    fn header_end(&self) -> Vec<Element<'_, Message>> {
        let mut elements = Vec::with_capacity(3);

        if let Some(term) = self.search_get() {
            if self.core.is_condensed() {
                elements.push(
                    //TODO: selected state is not appearing different
                    widget::button::icon(widget::icon::from_name("system-search-symbolic"))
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
                widget::button::icon(widget::icon::from_name("system-search-symbolic"))
                    .on_press(Message::SearchActivate)
                    .padding(8)
                    .into(),
            );
        }

        if self.new_folder_parent().is_some() {
            elements.push(
                widget::button::icon(widget::icon::from_name("folder-new-symbolic"))
                    .on_press(Message::NewFolder)
                    .padding(8)
                    .into(),
            );
        }

        let show_details = match self.context_page {
            ContextPage::Preview(..) => self.core.window.show_context,
            _ => false,
        };
        elements
            .push(menu::dialog_menu(&self.tab, &self.key_binds, show_details).map(Message::from));

        elements
    }

    fn nav_bar(&self) -> Option<Element<'_, cosmic::Action<Self::Message>>> {
        if !self.core().nav_bar_active() {
            return None;
        }

        let nav_model = self.nav_model()?;

        let mut nav = cosmic::widget::nav_bar(nav_model, |entity| {
            cosmic::action::cosmic(cosmic::app::Action::NavBar(entity))
        })
        .close_icon(
            widget::icon::from_name("media-eject-symbolic")
                .size(16)
                .icon(),
        )
        .into_container();

        if !self.core().is_condensed() {
            nav = nav.max_width(280);
        }

        Some(behind_message(
            nav.width(Length::Shrink).height(Length::Fill),
            self.shown_message().is_some(),
        ))
    }

    fn nav_model(&self) -> Option<&segmented_button::SingleSelectModel> {
        Some(&self.nav_model)
    }

    fn on_app_exit(&mut self) -> Option<Message> {
        self.result_opt = Some(DialogResult::Cancel);
        None
    }

    fn on_nav_select(&mut self, entity: segmented_button::Entity) -> Task<Message> {
        self.nav_model.activate(entity);
        if let Some(location) = self.nav_model.data::<Location>(entity) {
            let message = Message::TabMessage(tab::Message::SidebarLocation(location.clone()));
            return self.update(message);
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

    fn on_escape(&mut self) -> Task<Message> {
        if self.tab.gallery {
            // Close gallery if open
            self.tab.gallery = false;
            return Task::none();
        }

        if !self.dialog_pages.is_empty() {
            return self.update(Message::DialogCancel);
        }

        if self.tab.edit_location.is_some() {
            // Close location editing if enabled
            self.tab.edit_location = None;
            return Task::none();
        }

        if self.search_get().is_some() {
            // Close search if open
            return self.search_set(None);
        }

        let had_focused_button = self.tab.select_focus_id().is_some();
        if self.tab.select_none() {
            if had_focused_button {
                // Unfocus if there was a focused button
                return widget::button::focus(widget::Id::unique());
            }
            return Task::none();
        }

        // Close the dialog if the focused widget is the dialog's main text input instead of
        // unfocussing the widget.
        if let operation::Outcome::Some(focused) = operation::focusable::find_focused().finish()
            && self.dialog_text_input == focused
        {
            return self.update(Message::Cancel);
        }

        self.update(Message::Cancel)
    }

    /// Handle application events here.
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::None => {}
            Message::Cancel => {
                self.result_opt = Some(DialogResult::Cancel);
                return window::close(self.flags.window_id);
            }
            Message::Choice(choice_i, option_i) => {
                if let Some(choice) = self.choices.get_mut(choice_i) {
                    match choice {
                        DialogChoice::CheckBox { value, .. } => *value = option_i > 0,
                        DialogChoice::ComboBox {
                            options, selected, ..
                        } => {
                            if option_i < options.len() {
                                *selected = Some(option_i);
                            } else {
                                *selected = None;
                            }
                        }
                    }
                }
            }
            Message::Config(config) => {
                if config != self.flags.config {
                    log::info!("update config");
                    // Don't overwrite military time
                    let military_time = self.flags.config.tab.military_time;
                    self.flags.config = config;
                    self.flags.config.tab.military_time = military_time;
                    return self.update_config();
                }
            }
            Message::DialogCancel => {
                self.dialog_pages.pop_front();
                return self.look_up_name();
            }
            Message::DialogComplete => {
                if !self.name_lookup.submit() {
                    return Task::none();
                }
                if let Some(dialog_page) = self.dialog_pages.pop_front() {
                    match dialog_page {
                        DialogPage::NewFolder { parent, name } => {
                            let path = parent.join(name);
                            let create = ask::ask(
                                move || match fs::create_dir(&path) {
                                    Ok(()) => Some(path),
                                    Err(err) => {
                                        log::warn!("failed to create {}: {}", path.display(), err);
                                        None
                                    }
                                },
                                |created| created,
                            );
                            let show = create.and_then(|path| {
                                let folder = Location::Path(path);
                                Task::done(cosmic::action::app(Message::TabMessage(
                                    tab::Message::Location(folder),
                                )))
                            });
                            return Task::batch([self.look_up_name(), show]);
                        }
                        DialogPage::Replace { path } => return self.finish(vec![path]),
                    }
                }
            }
            Message::DialogUpdate(dialog_page) => {
                if !self.dialog_pages.is_empty() {
                    self.dialog_pages[0] = dialog_page;
                }
                return self.look_up_name();
            }
            Message::Escape => return self.on_escape(),
            // Escape also arrives as `Message::Escape`, and the other keys do nothing
            Message::DialogKey(modifiers, key) => {
                if key == Key::Named(Named::Tab) && !modifiers.control() {
                    return if modifiers.shift() {
                        cosmic::iced::widget::operation::focus_previous()
                    } else {
                        cosmic::iced::widget::operation::focus_next()
                    };
                }
            }
            Message::Filename(new_filename) => {
                self.picked = None;
                if let DialogKind::SaveFile { filename } = &mut self.flags.kind {
                    *filename = new_filename;
                }
                // Search results elsewhere can have the same name
                self.tab
                    .select_paths(self.save_path().into_iter().collect());
            }
            Message::Filter(filter_i) => {
                if filter_i < self.filters.len() {
                    self.filter_selected = Some(filter_i);
                } else {
                    self.filter_selected = None;
                }
                return self.apply_filter();
            }
            Message::Key(modifiers, key, physical_key, text) => {
                for (key_bind, action) in &self.key_binds {
                    if key_bind.matches(modifiers, &key, Some(&physical_key)) {
                        return self.update(Message::from(action.message()));
                    }
                }

                // Check key binds from accept label
                if let Some(key_bind) = &self.accept_label.key_bind_opt
                    && key_bind.matches(modifiers, &key, Some(&physical_key))
                {
                    return self.update(if self.flags.kind.save() {
                        Message::Save
                    } else {
                        Message::Open
                    });
                }

                // Uncaptured keys with only shift modifiers go to the search or location box
                if !modifiers.logo()
                    && !modifiers.control()
                    && !modifiers.alt()
                    && matches!(key, Key::Character(_))
                    && let Some(text) = text
                {
                    match self.flags.config.type_to_search {
                        TypeToSearch::Recursive => {
                            let mut term = self.search_get().unwrap_or_default().to_string();
                            term.push_str(&text);
                            return self.search_set(Some(term));
                        }
                        TypeToSearch::EnterPath => {
                            let location = (self.tab.edit_location)
                                .as_ref()
                                .map_or_else(|| &self.tab.location, |x| &x.location);
                            // Try to add text to end of location
                            if let Some(path) = location.path_opt() {
                                let mut path_string = path.to_string_lossy().to_string();
                                path_string.push_str(&text);
                                self.tab.edit_location =
                                    Some(location.with_path_text(&path_string).into());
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

                            self.tab.select_by_prefix(&self.type_select_prefix);
                            if let Some(offset) = self.tab.select_focus_scroll() {
                                return scrollable::scroll_to(
                                    self.tab.scrollable_id.clone(),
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
            Message::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers;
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
                                unmounted.push(Location::Path(old_path));
                            }
                        }
                    }
                }

                // Go back to home in any tabs that were unmounted
                let mut commands = Vec::new();
                {
                    let home_location = Location::Path(home_dir());
                    // Unless it is being left
                    if unmounted.contains(&self.tab.location)
                        && unmounted.contains(&self.tab.heading().at)
                    {
                        let home = tab::Message::Go(home_location);
                        commands.push(self.update(Message::TabMessage(home)));
                    }
                }

                // Insert new items
                self.mounter_items.insert(mounter_key, mounter_items);

                // Update nav bar
                //TODO: this could change favorites IDs while they are in use
                commands.push(self.update_nav_model());

                return Task::batch(commands);
            }
            Message::Mouse(window_id, _button) => {
                if self.core.main_window_id() == Some(window_id) {
                    return Task::none();
                }
            }
            Message::NewFolder => {
                if let Some(parent) = self.new_folder_parent().cloned() {
                    self.dialog_pages.push_back(DialogPage::NewFolder {
                        parent,
                        name: String::new(),
                    });
                    return Task::batch([
                        self.look_up_name(),
                        widget::text_input::focus(self.dialog_text_input.clone()),
                    ]);
                }
            }
            Message::NameLookedUp(path, holder) => {
                let next = ask_name_holder(self.name_lookup.learn(&path, holder));
                if self.name_lookup.take_submitted() {
                    return Task::batch([next, self.update(Message::DialogComplete)]);
                }
                return next;
            }
            Message::NavPathFacts(path, facts) => {
                let again = self.nav_paths.learn(path.clone(), facts);
                let icon = self.nav_path_icon(&path);
                let location = Location::Path(path.clone());
                let entity = self.nav_model.iter().find(|entity| {
                    self.nav_model.data::<Location>(*entity) == Some(&location)
                        && self.nav_model.data::<MounterData>(*entity).is_none()
                });
                if let Some(entity) = entity {
                    self.nav_model.icon_set(entity, icon);
                }
                if again {
                    return self.nav_paths.look_up([path], |path, facts| {
                        cosmic::action::app(Message::NavPathFacts(path, facts))
                    });
                }
            }
            // The folder may have been left while its drive was slow to answer
            Message::WritableFolder(path, writable) => {
                if self.tab.location.path_opt() == Some(&path) {
                    self.writable_folder = writable.then_some(path);
                }
            }
            Message::NotifyEvents(events) => {
                log::debug!("{events:?}");
                self.tab.invalidate_dir_size_events(&events);
                let changed = events.iter().flat_map(|event| &event.paths);
                let mut tasks = vec![ask_name_holder(self.name_lookup.recheck(changed))];
                tasks.push(self.update_watcher());

                if let Some(path) = self.tab.location.path_opt().cloned() {
                    let mut contains_change = false;
                    for event in &events {
                        for event_path in &event.paths {
                            // The additional Details watches do not change the search listing.
                            if matches!(self.tab.location, Location::Search(..))
                                && event_path != &path
                                && event_path.parent() != Some(path.as_path())
                            {
                                continue;
                            }
                            if event_path.starts_with(&path) {
                                if let notify::EventKind::Modify(
                                    notify::event::ModifyKind::Metadata(_)
                                    | notify::event::ModifyKind::Data(_),
                                ) = event.kind
                                {
                                    self.tab.notice_changed_file(event_path);
                                } else {
                                    // Any other events reload the whole tab
                                    contains_change = true;
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(files) = self.tab.look_up_changed_files() {
                        tasks.push(self.run_tab_command(files));
                    }
                    if contains_change {
                        tasks.push(self.rescan_tab(None));
                    }
                }
                return Task::batch(tasks);
            }
            Message::NotifyWatcher(mut watcher_wrapper) => match watcher_wrapper.watcher_opt.take()
            {
                Some(watcher) => {
                    self.watcher_opt = Some(FolderWatch::new(watcher));
                    return self.update_watcher();
                }
                None => {
                    log::warn!("message did not contain notify watcher");
                }
            },
            Message::Open => {
                let ask = |chosen| cosmic::action::app(Message::OpenChosen(chosen));
                return match self.tab.chosen().known_or_ask(ask) {
                    Ok(chosen) => self.open_chosen(chosen),
                    Err(ask) => ask,
                };
            }
            // Unless something else was chosen meanwhile
            Message::OpenChosen(chosen) if self.tab.chosen().paths == chosen.paths => {
                return self.open_chosen(chosen);
            }
            Message::PickChosen(chosen) if self.tab.chosen().paths == chosen.paths => {
                self.pick_chosen(chosen);
            }
            Message::OpenChosen(_) | Message::PickChosen(_) => {}
            Message::OpenItemLocation => {
                if !self.tab.offers_item_location() {
                    return Task::none();
                }
                let paths: Vec<_> = self
                    .tab
                    .column_sort()
                    .into_iter()
                    .flatten()
                    .filter(|(_, item)| item.state.selected)
                    .filter_map(|(_, item)| item.path_opt().cloned())
                    .collect();
                return self.show_in_folder(&paths, false);
            }
            Message::Preview => {
                self.context_page = ContextPage::Preview(None, PreviewKind::Selected);
                return self.with_dialog_config(|config| {
                    config.show_details = !config.show_details;
                });
            }
            Message::Save => {
                if let Some(path) = self.save_path() {
                    return ask::ask(
                        move || {
                            let kind = PathKind::of(&path);
                            (path, kind)
                        },
                        |(path, kind)| cosmic::action::app(Message::SaveTo(path, kind)),
                    );
                }
            }
            // Unless something else was chosen meanwhile, or Save pressed twice
            Message::SaveTo(path, kind)
                if self.save_path().as_ref() == Some(&path) && self.dialog_pages.is_empty() =>
            {
                match kind {
                    PathKind::Folder => {
                        let folder = tab::Message::Location(Location::Path(path));
                        return self.update(Message::TabMessage(folder));
                    }
                    PathKind::File => {
                        self.dialog_pages.push_back(DialogPage::Replace { path });
                        return widget::button::focus(REPLACE_BUTTON_ID.clone());
                    }
                    PathKind::Missing => return self.finish(vec![path]),
                }
            }
            Message::SaveTo(..) => {}
            Message::ScrollTab(scroll_speed) => {
                return self.update(Message::TabMessage(tab::Message::ScrollTab(
                    f32::from(scroll_speed) / 10.0,
                )));
            }
            Message::SearchActivate => {
                let mut tasks = vec![];

                if self.search_get().is_none() {
                    tasks.push(self.search_set(Some(String::new())));
                } else {
                    tasks.push(widget::text_input::focus(self.search_id.clone()));
                }

                return Task::batch(tasks);
            }
            Message::SearchClear => {
                return self.search_set(None);
            }
            Message::SearchInput(input) => {
                return self.search_set(Some(input));
            }
            Message::TabMessage(tab_message) => {
                let click_i_opt = match tab_message {
                    tab::Message::Click(click_i_opt) => click_i_opt,
                    _ => None,
                };

                let counting_details = matches!(tab_message, tab::Message::CalculateDirSizes(_));
                let tab_commands = self.tab.update(tab_message, self.modifiers);

                let mut commands = Vec::new();
                // Update filename box when anything is selected
                if self.flags.kind.save()
                    && let Some(click_i) = click_i_opt
                    && let Some(items) = self.tab.items_opt()
                    && items.get(click_i).is_some_and(|item| item.state.selected)
                {
                    let ask = |chosen| cosmic::action::app(Message::PickChosen(chosen));
                    match self.tab.chosen().known_or_ask(ask) {
                        Ok(chosen) => self.pick_chosen(chosen),
                        Err(ask) => commands.push(ask),
                    }
                }

                if counting_details {
                    commands.push(self.update_watcher());
                }
                for tab_command in tab_commands {
                    match tab_command {
                        tab::Command::Action(action) => {
                            commands.push(self.update(Message::from(action.message())));
                        }
                        tab::Command::ChangeLocation(_tab_title, _location, selection_paths) => {
                            commands.push(Task::batch([
                                self.update_watcher(),
                                self.rescan_tab(selection_paths),
                            ]));
                        }
                        tab::Command::Surface(action) => {
                            let action = action.map(Message::TabMessage);
                            commands.push(self.update(Message::Surface(action)));
                        }
                        command @ tab::Command::Iced(_) => {
                            commands.push(self.run_tab_command(command));
                        }
                        tab::Command::PickFile(path) => self.pick(path),
                        // The sidebar marks the entry clicked last
                        tab::Command::SidebarClickGivenUp => {}
                        tab::Command::SidebarFile {
                            location,
                            kind,
                            admitted,
                        } => {
                            if let Some(path) = location.into_path_opt() {
                                commands.push(self.choose_pinned(path, kind, admitted));
                            }
                        }
                        tab::Command::OpenFile(paths) => {
                            if self.flags.kind.save() {
                                if let Some(path) = paths.into_iter().next() {
                                    self.pick(path);
                                }
                                commands.push(self.update(Message::Save));
                            } else if !self.flags.kind.is_dir() {
                                commands.push(self.update(Message::Open));
                            }
                        }
                        tab::Command::Preview(kind) => {
                            self.context_page = ContextPage::Preview(None, kind);
                            commands.push(self.with_dialog_config(|config| {
                                config.show_details = true;
                            }));
                        }
                        tab::Command::WindowDrag => {
                            commands.push(window::drag(self.flags.window_id));
                        }
                        tab::Command::WindowToggleMaximize => {
                            commands.push(window::toggle_maximize(self.flags.window_id));
                        }
                        tab::Command::AutoScroll(scroll_speed) => {
                            // converting an f32 to an i16 here by multiplying by 10 and casting to i16
                            // further resolution isn't necessary
                            if let Some(scroll_speed_float) = scroll_speed {
                                self.auto_scroll_speed = Some((scroll_speed_float * 10.0) as i16);
                            } else {
                                self.auto_scroll_speed = None;
                            }
                        }
                        tab::Command::SetSort(_, heading_options, direction) => {
                            self.flags.state.dialog_sort_name = (heading_options, direction);
                            if let Some(state_handler) = self.flags.state_handler.as_ref()
                                && let Err(err) = state_handler.set::<&(HeadingOptions, bool)>(
                                    "dialog_sort_name",
                                    &self.flags.state.dialog_sort_name,
                                )
                            {
                                log::warn!("Failed to save dialog sort name: {err:?}");
                            }
                        }
                        unsupported => {
                            log::warn!("{unsupported:?} not supported in dialog mode");
                        }
                    }
                }
                return Task::batch(commands);
            }
            Message::TabRescan(location, parent_item_opt, mut items, selection_paths) => {
                let searches = location.is_same_search_scope(&self.tab.location);
                if searches || location == self.tab.location {
                    self.tab.record_dir_size_scan(&items);
                    if let Some(filter) = &self.tab.type_filter {
                        items.retain(|item| filter.admits_item(item));
                    }

                    // Select based on filename
                    if let Some(save_path) = self.save_path() {
                        for item in &mut items {
                            item.state.selected = item.path_opt() == Some(&save_path);
                        }
                    }

                    self.tab.parent_item_opt = parent_item_opt;
                    // A search lists its results itself, and may have begun to
                    if !searches {
                        self.tab.set_filtered_items(items);
                    }

                    let mut tasks = vec![self.update_watcher()];
                    if let Some(mut selection_paths) = selection_paths {
                        if !self.flags.kind.multiple() {
                            selection_paths.truncate(1);
                        }
                        self.tab.select_paths(selection_paths);
                        // The selected item has its position only after the folder is drawn.
                        tasks.push(Task::done(cosmic::action::app(Message::TabMessage(
                            tab::Message::ScrollToFocused,
                        ))));
                    }

                    // Reset focus on location change
                    if self.search_get().is_some() {
                        tasks.push(widget::text_input::focus(self.search_id.clone()));
                    } else if let DialogKind::SaveFile { filename } = &self.flags.kind {
                        tasks.push(Task::batch([
                            widget::text_input::focus(self.filename_id.clone()),
                            widget::text_input::select_until_last(
                                self.filename_id.clone(),
                                filename,
                                '.',
                            ),
                        ]));
                    } else {
                        tasks.push(widget::text_input::focus(self.filename_id.clone()));
                    }
                    return Task::batch(tasks);
                }
            }
            Message::TabView(view) => {
                return self.with_dialog_config(|config| {
                    config.view = view;
                });
            }
            Message::TimeConfigChange(time_config) => {
                self.flags.config.tab.military_time = time_config.military_time;
                return self.update_config();
            }
            Message::ToggleFoldersFirst => {
                return self.with_dialog_config(|config| {
                    config.folders_first = !config.folders_first;
                });
            }
            Message::ToggleShowHidden => {
                return self.with_dialog_config(|config| {
                    config.show_hidden = !config.show_hidden;
                });
            }
            Message::ZoomDefault => {
                return self.with_dialog_config(|config| {
                    zoom_to_default(config.view, &mut config.icon_sizes);
                });
            }
            Message::ZoomIn => {
                return self.with_dialog_config(|config| {
                    zoom_in_view(config.view, &mut config.icon_sizes);
                });
            }
            Message::ZoomOut => {
                return self.with_dialog_config(|config| {
                    zoom_out_view(config.view, &mut config.icon_sizes);
                });
            }
            Message::Surface(action) => {
                return cosmic::task::message(cosmic::Action::Surface(action));
            }
        }

        Task::none()
    }

    /// Creates a view after each update.
    fn view(&self) -> Element<'_, Message> {
        let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();

        let mut col = widget::column::with_capacity(2);

        if self.core.is_condensed()
            && let Some(term) = self.search_get()
        {
            col = col.push(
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

        col = col.push(
            self.tab
                .view(
                    &self.key_binds,
                    &self.modifiers,
                    false,
                    &[],
                    &crate::templates::NO_TEMPLATES,
                )
                .map(Message::TabMessage),
        );

        col.into()
    }

    fn subscription(&self) -> Subscription<Message> {
        struct WatcherSubscription;
        struct TimeSubscription;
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
                        Some(Message::Key(modifiers, key, physical_key, text))
                    }
                    event::Status::Captured => {
                        if key == Key::Named(Named::Escape) {
                            Some(Message::Escape)
                        } else {
                            None
                        }
                    }
                },
                Event::Keyboard(KeyEvent::ModifiersChanged(modifiers)) => {
                    Some(Message::ModifiersChanged(modifiers))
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
                stream::channel(100, {
                    |mut output: futures::channel::mpsc::Sender<_>| async move {
                        let watcher_res = {
                            let mut output = output.clone();
                            new_debouncer(
                                time::Duration::from_millis(250),
                                Some(time::Duration::from_millis(250)),
                                move |events_res: notify_debouncer_full::DebounceEventResult| {
                                    match events_res {
                                        Ok(mut events) => {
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
                    }
                })
            }),
            self.tab.subscription().map(Message::TabMessage),
        ];

        if self.core.window.show_context
            && let ContextPage::Preview(_, kind) = &self.context_page
        {
            let preview = self.tab.preview_subscription(kind);
            subscriptions.push(preview.map(Message::TabMessage));
        }

        if let Some(scroll_speed) = self.auto_scroll_speed {
            subscriptions.push(
                iced::time::every(time::Duration::from_millis(10))
                    .with(scroll_speed)
                    .map(|(scroll_speed, _)| Message::ScrollTab(scroll_speed)),
            );
        }

        subscriptions.extend(MOUNTERS.iter().map(|(key, mounter)| {
            mounter
                .subscription()
                .with(*key)
                .map(|(key, mounter_message)| {
                    if let MounterMessage::Items(items) = mounter_message {
                        Message::MounterItems(key, items)
                    } else {
                        log::warn!("{mounter_message:?} not supported in dialog mode");
                        Message::None
                    }
                })
        }));

        Subscription::batch(subscriptions)
    }
}

#[cfg(test)]
mod settle_tests;

#[cfg(all(test, target_os = "linux"))]
mod stalled_drive_tests;

#[cfg(test)]
mod sidebar_tests;

#[cfg(test)]
mod new_folder_tests;

#[cfg(test)]
mod chosen_file_tests;

#[cfg(test)]
mod item_location_tests;

#[cfg(test)]
mod open_question_tests;
