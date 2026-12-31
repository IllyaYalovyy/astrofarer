// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use crate::app::App;
use bstr::{BString, ByteSlice, ByteVec};
use cosmic::{Application, widget};
pub use mime_guess::Mime;
#[cfg(feature = "desktop")]
use notify_debouncer_full::notify;
use rustc_hash::{FxHashMap, FxHashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock, atomic};
use std::time::{self, Instant};
use std::{fs, io, process};

#[cfg(feature = "desktop")]
pub async fn watch(mut emitter: impl FnMut() + 'static + Send) {
    let watcher_result = notify_debouncer_full::new_debouncer(
        time::Duration::from_millis(250),
        Some(time::Duration::from_millis(250)),
        move |event_res: notify_debouncer_full::DebounceEventResult| {
            let Ok(events) = event_res else {
                return;
            };

            if events.iter().any(|event| {
                event.kind.is_create() || event.kind.is_modify() || event.kind.is_remove()
            }) {
                emitter();
            }
        },
    );

    if let Ok(mut watcher) = watcher_result {
        let system_paths = cosmic_mime_apps::list_paths();
        let local_paths = (|| {
            let base_dirs = xdg::BaseDirectories::new();
            let Some(home) = base_dirs.get_config_home() else {
                return Err(std::io::Error::other("XDG config home not set"));
            };

            let Ok(desktop) = std::env::var("XDG_CURRENT_DESKTOP") else {
                return Err(std::io::Error::other("XDG_CURRENT_DESKTOP unset"));
            };

            let default_mimeapps = home.join("mimeapps.list");
            let desktop_mimeapps =
                home.join([&desktop.to_ascii_lowercase(), "-mimeapps.list"].concat());

            Ok([desktop_mimeapps, default_mimeapps])
        })()
        .ok();

        for path in system_paths
            .iter()
            .chain(local_paths.as_ref().into_iter().flatten())
        {
            _ = watcher.watch(path.as_path(), notify::RecursiveMode::NonRecursive);
        }

        std::future::pending().await
    }
}

/// The commands that `exec` starts for these paths. `folder` stands for `%d`, which desktop
/// entries no longer use and custom tools do.
pub fn exec_to_command(
    exec: &str,
    entry_name: &str,
    entry_path: Option<&Path>,
    path_opt: &[impl AsRef<OsStr>],
    folder: Option<&Path>,
) -> Option<Vec<process::Command>> {
    let arguments = shlex::split(exec)?;

    if arguments.is_empty() {
        tracing::error!("command does not contain any arguments");
        return None;
    }

    let mut commands = Vec::new();

    let paths = path_opt
        .iter()
        .map(AsRef::as_ref)
        .map(Some)
        .chain(std::iter::repeat_n(
            None,
            if path_opt.is_empty() { 1 } else { 0 },
        ));

    for path in paths {
        let mut batch_process = false;
        let mut args = Vec::with_capacity(arguments.len());
        let mut all_paths_used = false;

        for argument in arguments.iter().skip(1) {
            let mut new_argument = BString::new(Vec::with_capacity(argument.capacity()));
            let mut chars = argument.chars();
            while let Some(char) = chars.next() {
                // https://specifications.freedesktop.org/desktop-entry/latest/exec-variables.html
                if char == '%' {
                    match chars.next() {
                        Some('%') => new_argument.push_char(char),
                        Some('c') => new_argument.push_str(entry_name),
                        Some('k') => {
                            if let Some(path) = entry_path {
                                new_argument.push_str(path.as_os_str().as_bytes());
                            }
                        }

                        Some('d') => {
                            if let Some(folder) = folder {
                                new_argument.push_str(folder.as_os_str().as_bytes());
                            }
                        }

                        // %f and %u behave the same in a file manager.
                        Some('f' | 'u') => {
                            if let Some(path) = path
                                && !all_paths_used
                            {
                                // TODO: files on remote file systems should be copied to a temporary local file.
                                batch_process = true;
                                new_argument.push_str(path.as_bytes());
                            }
                        }

                        // %F and %U behave the same in a file manager.
                        Some('F') | Some('U')
                            if !batch_process && !all_paths_used && new_argument.is_empty() =>
                        {
                            all_paths_used = true;
                            for path in path_opt.iter().map(AsRef::as_ref) {
                                args.push(BString::new(path.as_bytes().to_owned()));
                            }
                        }

                        _ => (),
                    }
                } else {
                    new_argument.push_char(char);
                }
            }

            if !new_argument.is_empty() || argument.is_empty() {
                args.push(new_argument);
            }
        }

        let mut command = process::Command::new(&arguments[0]);

        for arg in args {
            match arg.to_os_str() {
                Ok(arg) => {
                    command.arg(arg);
                }
                Err(_) => {
                    tracing::error!("invalid string encoding in command");
                    return None;
                }
            }
        }

        commands.push(command);

        if !batch_process {
            break;
        }
    }

    #[cfg(debug_assertions)]
    for command in &commands {
        log::debug!(
            "Parsed program {} with args: {:?}",
            command.get_program().to_string_lossy(),
            command.get_args()
        );
    }

    Some(commands)
}

/// Human readable name of a file type, such as "PNG image", from the shared-mime-info
/// database. Uses the untranslated description; falls back to the MIME type itself.
pub fn mime_description(mime: &Mime) -> String {
    let relative = format!("mime/{}.xml", mime.essence_str());
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        });
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let dirs = data_home
        .into_iter()
        .chain(std::env::split_paths(&data_dirs));
    for dir in dirs {
        if let Ok(xml) = fs::read_to_string(dir.join(&relative))
            && let Some(comment) = xml_comment(&xml)
        {
            return comment;
        }
    }
    mime.essence_str().to_string()
}

/// The first `<comment>` element without a language, which is the English one.
fn xml_comment(xml: &str) -> Option<String> {
    let start = xml.find("<comment>")? + "<comment>".len();
    let end = start + xml[start..].find("</comment>")?;
    let text = xml[start..end].trim();
    if text.is_empty() {
        return None;
    }
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// Whether `mime` is an installable RPM or Debian package. Astrofarer never installs one: it
/// hands the file to an installer, or asks which application to use.
pub fn is_package(mime: &Mime) -> bool {
    matches!(
        mime.essence_str(),
        "application/x-rpm"
            | "application/x-redhat-package-manager"
            | "application/x-source-rpm"
            | "application/vnd.debian.binary-package"
            | "application/x-deb"
            | "application/x-debian-package"
    )
}

/// Whether a desktop entry with these categories installs the packages it is registered for.
/// Archive tools register for them too, to show what is inside.
#[cfg(feature = "desktop")]
fn is_installer(categories: &[&str]) -> bool {
    !categories.contains(&"Archiving")
        && (categories.contains(&"PackageManager") || categories.contains(&"System"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MimeAppMatch {
    Exact,
    Related,
    Other,
}

#[derive(Clone, Debug)]
pub struct MimeApp {
    pub id: String,
    pub path: Option<PathBuf>,
    pub name: String,
    pub exec: Option<String>,
    installer: bool,
    icon_name: Box<str>,
    icon: std::sync::OnceLock<widget::icon::Handle>,
    is_default: Arc<RwLock<FxHashSet<Box<str>>>>,
    no_display: Arc<AtomicBool>,
}

impl MimeApp {
    /// Launches it for `path`, a file of type `mime`, using `spawn`. Returns the type that it is
    /// then to be made the default for, see [`MimeAppCache::save_default`], if `make_default` is
    /// set.
    pub fn open(
        &self,
        mime: &Mime,
        path: &Path,
        make_default: bool,
        spawn: impl FnOnce(&mut process::Command) -> io::Result<()>,
    ) -> io::Result<Option<Mime>> {
        let mut command = self
            .command(&[path])
            .and_then(|commands| commands.into_iter().next())
            .ok_or_else(|| io::Error::other("failed to get command"))?;
        spawn(&mut command)?;
        Ok(make_default.then(|| mime.clone()))
    }

    pub fn command<O: AsRef<OsStr>>(&self, path_opt: &[O]) -> Option<Vec<process::Command>> {
        exec_to_command(
            self.exec.as_deref()?,
            &self.name,
            self.path.as_deref(),
            path_opt,
            None,
        )
    }

    #[cfg(test)]
    pub fn for_test(id: &str, name: &str, default_for: &[&str]) -> Self {
        Self {
            id: id.to_string(),
            path: None,
            name: name.to_string(),
            exec: Some(format!("/usr/bin/{id} %f")),
            installer: false,
            icon_name: "".into(),
            icon: Default::default(),
            is_default: Arc::new(RwLock::new(
                default_for.iter().map(|m| (*m).into()).collect(),
            )),
            no_display: Default::default(),
        }
    }

    /// Whether this application is offered to open a file of type `mime`. Astrofarer is not
    /// for archives or packages: launched with one, it only shows it in its folder.
    pub fn can_open(&self, mime: &Mime) -> bool {
        !(crate::archive::SUPPORTED_ARCHIVE_TYPES.contains(&mime.essence_str()) || is_package(mime))
            || !self.is_astrofarer()
    }

    /// Whether opening a file of type `mime` may start this application, registered for
    /// `registered`, without asking. A package only goes to an installer or to the
    /// application chosen as the default.
    pub fn opens_directly(&self, registered: &Mime, mime: &Mime) -> bool {
        self.can_open(mime) && (!is_package(mime) || self.installer || self.is_default(registered))
    }

    /// Whether this is Astrofarer, by its own desktop entry or another one that runs it.
    fn is_astrofarer(&self) -> bool {
        self.id == App::APP_ID
            || self
                .exec
                .as_deref()
                .and_then(shlex::split)
                .and_then(|arguments| arguments.into_iter().next())
                .is_some_and(|program| Path::new(&program).ends_with("astrofarer"))
    }

    pub fn is_default(&self, mime: &Mime) -> bool {
        self.is_default.read().unwrap().contains(mime.essence_str())
    }

    pub fn no_display(&self) -> bool {
        self.no_display.load(atomic::Ordering::Relaxed)
    }

    pub fn icon(&self) -> widget::icon::Handle {
        self.icon
            .get_or_init(|| {
                let name = &*self.icon_name;
                if name.starts_with('/') {
                    cosmic::widget::icon::from_path(PathBuf::from(name))
                } else {
                    cosmic::widget::icon::from_name(name).size(32).handle()
                }
            })
            .clone()
    }
}

// This allows usage of MimeApp in a dropdown
impl AsRef<str> for MimeApp {
    fn as_ref(&self) -> &str {
        &self.name
    }
}

#[derive(Debug)]
pub struct MimeAppCache {
    apps: Vec<Arc<MimeApp>>,
    cache: FxHashMap<Mime, Vec<Arc<MimeApp>>>,
    terminals: Vec<Arc<MimeApp>>,
}

impl MimeAppCache {
    pub fn new() -> Self {
        let mut mime_app_cache = Self {
            apps: Vec::new(),
            cache: FxHashMap::default(),
            terminals: Vec::new(),
        };
        mime_app_cache.reload();
        mime_app_cache
    }

    #[cfg(test)]
    pub fn for_test(apps: Vec<Arc<MimeApp>>) -> Self {
        Self {
            apps,
            cache: FxHashMap::default(),
            terminals: Vec::new(),
        }
    }

    pub fn get_apps_for_mime(
        &self,
        mime_type: &Mime,
        include_other: bool,
    ) -> Vec<(&Arc<MimeApp>, MimeAppMatch)> {
        let mut results = Vec::new();
        let mut dedupe = FxHashSet::default();

        // start with exact matches
        results.extend(
            self.get(mime_type)
                .iter()
                .filter(|&mime_app| dedupe.insert(&mime_app.id))
                .map(|mime_app| (mime_app, MimeAppMatch::Exact)),
        );

        let include_mime = match mime_type.type_().as_str() {
            "audio" => Some("video/mp4".parse::<Mime>().expect("video/mp4 mime")),
            "text" => Some(mime_guess::mime::TEXT_PLAIN),
            _ => None,
        };

        if let Some(mime) = include_mime {
            results.extend(
                self.get(&mime)
                    .iter()
                    .filter(|&mime_app| dedupe.insert(&mime_app.id))
                    .map(|mime_app| (mime_app, MimeAppMatch::Exact)),
            );
        }

        // grab matches based off of subclass / parent mime type
        if let Some(parent_types) = crate::mime_icon::parent_mime_types(mime_type) {
            for parent_type in parent_types {
                results.extend(
                    self.get(&parent_type)
                        .iter()
                        .filter(|&mime_app| dedupe.insert(&mime_app.id))
                        .map(|mime_app| (mime_app, MimeAppMatch::Related)),
                );
            }
        }

        if include_other {
            results.extend({
                let mut apps = self
                    .apps()
                    .iter()
                    .filter(|mime_app| !mime_app.no_display())
                    .filter(|&mime_app| dedupe.insert(&mime_app.id))
                    .map(|mime_app| (mime_app, MimeAppMatch::Other))
                    .collect::<Vec<_>>();
                apps.sort_by(|(a, _), (b, _)| {
                    crate::localize::LANGUAGE_SORTER.compare(&a.name, &b.name)
                });
                apps
            });
        }

        results.retain(|(app, _)| app.can_open(mime_type));
        results
    }

    #[cfg(not(feature = "desktop"))]
    pub fn reload(&mut self) {}

    /// Reload mime types and their known app associations and defaults.
    #[cfg(feature = "desktop")]
    pub fn reload(&mut self) {
        use crate::localize::LANGUAGE_SORTER;
        use crate::mime_icon;
        use cosmic::desktop::fde;
        use std::borrow::Cow;

        let start = Instant::now();

        self.apps.clear();
        self.cache.clear();
        self.terminals.clear();

        let mut list = cosmic_mime_apps::List::default();
        let paths = cosmic_mime_apps::list_paths();
        list.load_from_paths(&paths);
        let mut user_list = cosmic_mime_apps::List::default();
        if let Some(config_home) = xdg::BaseDirectories::new().get_config_home() {
            let user_paths: Vec<_> = paths
                .iter()
                .filter(|path| path.starts_with(&config_home))
                .collect();
            user_list.load_from_paths(&user_paths);
        }
        let locales = fde::get_languages_from_env();
        let desktop_entries = fde::Iter::new(fde::default_paths()).entries(Some(&locales));
        let shared_mime_info = &*mime_icon::SHARED_MIME_INFO;
        let mut aliased_mimes = FxHashMap::default();

        for desktop_entry in desktop_entries {
            let name = desktop_entry
                .name(&locales)
                .unwrap_or_else(|| Cow::Borrowed(desktop_entry.id()));

            let app = Arc::new(MimeApp {
                id: desktop_entry.appid.clone(),
                path: Some(desktop_entry.path.clone()),
                name: name.into(),
                exec: desktop_entry.exec().map(String::from),
                installer: is_installer(&desktop_entry.categories().unwrap_or_default()),
                icon_name: desktop_entry.icon().unwrap_or_default().into(),
                icon: std::sync::OnceLock::new(),
                is_default: Arc::new(RwLock::default()),
                no_display: Arc::new(AtomicBool::new(false)),
            });

            tracing::info!(target: "mime-apps", id = app.id, "detected desktop entry");

            self.apps.push(app.clone());

            if desktop_entry
                .categories()
                .into_iter()
                .flatten()
                .any(|c| c == "TerminalEmulator")
            {
                self.terminals.push(app.clone());
            }

            // Cache associations defined by the desktop entry.
            let mime_types = desktop_entry.mime_type().unwrap_or_else(Vec::new);
            let associated_mime_types = mime_types.iter().filter_map(|m| {
                m.parse::<Mime>().ok().map(|mime| {
                    if let Some(unaliased) = shared_mime_info.unalias_mime_type(&mime) {
                        aliased_mimes.insert(unaliased.clone(), mime);
                        return unaliased;
                    }

                    mime
                })
            });

            for mime in associated_mime_types {
                let apps = self.cache.entry(mime.clone()).or_default();
                if apps.iter().all(|cached_app| cached_app.id != app.id) {
                    apps.push(app.clone());
                }
            }
        }

        // Cache added associations from mimeapps lists.
        for (mut added_mime, added_apps) in &list.added_associations {
            let _unaliased;
            if let Some(unaliased) = shared_mime_info.unalias_mime_type(added_mime) {
                aliased_mimes.insert(unaliased.clone(), added_mime.clone());
                _unaliased = unaliased;
                added_mime = &_unaliased;
            }

            for added_app in added_apps {
                if let Some(app) = self
                    .apps
                    .iter()
                    .find(|cached| cached.id.as_str() == added_app.as_ref())
                {
                    let apps = self.cache.entry(added_mime.clone()).or_default();
                    if apps.iter().all(|cached_app| cached_app.id != app.id) {
                        apps.push(app.clone());
                    }
                }
            }
        }

        // Remove associations
        for (mut removed_mime, removed_apps) in &list.removed_associations {
            let _unaliased;
            if let Some(unaliased) = shared_mime_info.unalias_mime_type(removed_mime) {
                aliased_mimes.insert(unaliased.clone(), removed_mime.clone());
                _unaliased = unaliased;
                removed_mime = &_unaliased;
            }

            for removed_app in removed_apps {
                if let Some(app) = self
                    .apps
                    .iter()
                    .find(|cached| cached.id.as_str() == removed_app.as_ref())
                    && let Some(apps) = self.cache.get_mut(removed_mime)
                {
                    apps.retain(|cached_app| cached_app.id != app.id);
                }
            }
        }

        // A default may name an app that does not declare the type, so the type needs an entry
        // for the defaults below to be applied to it.
        for (default_mime, default_apps) in &list.default_apps {
            let installed = default_apps.iter().any(|default_app| {
                let id = default_app.strip_suffix(".desktop").unwrap_or(default_app);
                self.apps.iter().any(|app| app.id == id)
            });
            if !installed {
                continue;
            }
            let mut mime = default_mime.clone();
            if let Some(unaliased) = shared_mime_info.unalias_mime_type(default_mime) {
                aliased_mimes.insert(unaliased.clone(), mime);
                mime = unaliased;
            }
            self.cache.entry(mime).or_default();
        }

        // Fetch defaults and sort apps by their default precedence.
        for (mime, mut apps) in std::mem::take(&mut self.cache).into_iter() {
            let defaults = list.default_app_for(&mime);
            let aliased_defaults = aliased_mimes
                .get(&mime)
                .and_then(|mime| list.default_app_for(mime));

            let cache = self
                .cache
                .entry(mime.clone())
                .or_insert_with(|| Vec::with_capacity(apps.len()));

            let desktop_id =
                |id: &'_ str| -> String { id.strip_suffix(".desktop").unwrap_or(id).to_string() };
            let mut precedence: Vec<String> = defaults
                .into_iter()
                .flatten()
                .chain(aliased_defaults.into_iter().flatten())
                .map(|id| desktop_id(id.as_ref()))
                .collect();
            // For a package the system's default counts only if it is an installer:
            // distributions also name archive tools. The user's own choice always counts.
            let package = is_package(&mime);
            if package {
                precedence.retain(|id| {
                    self.apps
                        .iter()
                        .any(|app| app.installer && app.id == id.as_str())
                });
                let chosen = user_list
                    .default_apps
                    .iter()
                    .filter(|(chosen_mime, _)| {
                        shared_mime_info
                            .unalias_mime_type(chosen_mime)
                            .as_ref()
                            .unwrap_or(chosen_mime)
                            == &mime
                    })
                    .flat_map(|(_, ids)| ids)
                    .map(|id| desktop_id(id.as_ref()));
                precedence.splice(0..0, chosen);
            }

            // Sort cached apps for this mime by default precedence.
            for default in precedence {
                let default = default.as_str();
                let mut found_any = false;
                apps.retain(|app| {
                    let found = app.id.as_str() == default;
                    if found {
                        app.is_default
                            .write()
                            .unwrap()
                            .insert(mime.essence_str().into());
                        cache.push(app.clone());
                        found_any = true;
                    }

                    !found
                });

                if !found_any
                    && cache.iter().all(|app| app.id != default)
                    && let Some(app) = self.apps.iter().find(|app| app.id == default)
                {
                    app.is_default
                        .write()
                        .unwrap()
                        .insert(mime.essence_str().into());
                    cache.push(app.clone());
                }
            }

            // Sort remaining apps by name, installers of a package first
            apps.sort_by(|a, b| {
                (package && !a.installer)
                    .cmp(&(package && !b.installer))
                    .then_with(|| LANGUAGE_SORTER.compare(&a.name, &b.name))
            });
            cache.extend_from_slice(&apps);

            tracing::debug!(target: "mime-apps", mime = mime.essence_str(), apps = ?(cache.iter().map(|app| &*app.id).collect::<Vec<&str>>()), "mime defaults found")
        }

        let associated: rustc_hash::FxHashSet<&str> = self
            .cache
            .values()
            .flatten()
            .map(|app| app.id.as_str())
            .collect();
        for app in &self.apps {
            app.no_display.store(
                !associated.contains(app.id.as_str()),
                atomic::Ordering::Relaxed,
            );
        }

        let elapsed = start.elapsed();
        tracing::info!(target: "mime-apps", "loaded mime app cache in {elapsed:?}");
    }

    pub fn apps(&self) -> &[Arc<MimeApp>] {
        &self.apps
    }

    pub fn get(&self, key: &Mime) -> &[Arc<MimeApp>] {
        self.cache.get(key).map_or(&[], Vec::as_slice)
    }

    pub fn icons(&self, key: &Mime) -> Vec<widget::icon::Handle> {
        self.cache
            .get(key)
            .map_or_else(Vec::new, |apps| apps.iter().map(|app| app.icon()).collect())
    }

    fn get_default_terminal() -> Option<String> {
        let output = process::Command::new("xdg-mime")
            .args(["query", "default", "x-scheme-handler/terminal"])
            .output()
            .ok()?;

        if !output.status.success() {
            return None;
        }

        String::from_utf8(output.stdout)
            .ok()
            .map(|string| string.trim().replace(".desktop", ""))
    }

    pub fn terminals(&self) -> &[Arc<MimeApp>] {
        &self.terminals
    }

    /// The preferred one of `terminals`. Runs `xdg-mime`.
    pub fn preferred_terminal(terminals: &[Arc<MimeApp>]) -> Option<&Arc<MimeApp>> {
        // Look for and return preferred terminals
        //TODO: fallback order beyond cosmic-term?

        let mut preference_order = vec!["com.system76.CosmicTerm".to_string()];

        if let Some(id) = Self::get_default_terminal() {
            preference_order.insert(0, id);
        }

        for id in &preference_order {
            for terminal in terminals {
                if &terminal.id == id {
                    return Some(terminal);
                }
            }
        }

        terminals.first()
    }

    #[cfg(not(feature = "desktop"))]
    pub fn save_default(mime: &Mime, id: &str) {
        log::warn!(
            "failed to set default handler for {mime:?} to {id:?}: desktop feature not enabled"
        );
    }

    /// Makes the application `id` the default for `mime` in the user's `mimeapps.list`. Caches
    /// read before that do not know it.
    #[cfg(feature = "desktop")]
    pub fn save_default(mime: &Mime, id: &str) {
        let Some(path) = cosmic_mime_apps::local_list_path() else {
            log::warn!("failed to find mimeapps.list path");
            return;
        };

        let text = match fs::read_to_string(&path) {
            Ok(string) => string,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    log::warn!("failed to read {}: {}", path.display(), err);
                    return;
                }
                String::new()
            }
        };

        let id = format!("{}.desktop", id.strip_suffix(".desktop").unwrap_or(id));
        if let Err(err) = fs::write(&path, with_default_app(&text, mime, &id)) {
            log::warn!("failed to write {}: {}", path.display(), err);
        }
    }
}

/// Returns `text`, the contents of a `mimeapps.list`, with `id` as the default for `mime`. Only
/// the one line changes; comments, other sections and other entries are kept as they are.
#[cfg(any(test, feature = "desktop"))]
fn with_default_app(text: &str, mime: &Mime, id: &str) -> String {
    const SECTION: &str = "[Default Applications]";
    let entry = format!("{}={};", mime.essence_str(), id);
    let key = format!("{}=", mime.essence_str());

    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let section_start = lines.iter().position(|line| line.trim() == SECTION);
    match section_start {
        Some(start) => {
            let end = lines[start + 1..]
                .iter()
                .position(|line| line.trim_start().starts_with('['))
                .map_or(lines.len(), |i| start + 1 + i);
            match lines[start + 1..end]
                .iter()
                .position(|line| line.trim_start().starts_with(&key))
            {
                Some(i) => lines[start + 1 + i] = entry,
                None => {
                    // Insert after the last entry of the section, before trailing blank lines
                    let mut at = end;
                    while at > start + 1 && lines[at - 1].trim().is_empty() {
                        at -= 1;
                    }
                    lines.insert(at, entry);
                }
            }
        }
        None => {
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(SECTION.to_string());
            lines.push(entry);
        }
    }
    let mut string = lines.join("\n");
    string.push('\n');
    string
}

impl Default for MimeAppCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Fixtures for scenarios that write `mimeapps.list`. They run in a child copy of the test binary
/// started with private XDG directories, so the environment shared by the other tests is never
/// changed and the user's files are never touched.
#[cfg(all(test, feature = "desktop"))]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
