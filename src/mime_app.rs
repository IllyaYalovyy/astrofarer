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

pub fn exec_to_command(
    exec: &str,
    entry_name: &str,
    entry_path: Option<&Path>,
    path_opt: &[impl AsRef<OsStr>],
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
        // Add a single `None` if no path was given.
        .chain(std::iter::repeat_n(
            None,
            if path_opt.is_empty() { 1 } else { 0 },
        ));

    for path in paths {
        let mut batch_process = false;
        let mut args = Vec::with_capacity(arguments.len());
        let mut field_code_used = false;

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

                        // %f and %u behave the same in a file manager.
                        Some('f' | 'u') => {
                            if let Some(path) = path
                                && !field_code_used
                            {
                                // TODO: files on remote file systems should be copied to a temporary local file.
                                batch_process = true;
                                field_code_used = true;
                                new_argument.push_str(path.as_bytes());
                            }
                        }

                        // %F and %U behave the same in a file manager.
                        Some('F') | Some('U') if !field_code_used && new_argument.is_empty() => {
                            field_code_used = true;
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

            if !new_argument.is_empty() {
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
    //TODO: move to libcosmic, support multiple files
    pub fn command<O: AsRef<OsStr>>(&self, path_opt: &[O]) -> Option<Vec<process::Command>> {
        exec_to_command(
            self.exec.as_deref()?,
            &self.name,
            self.path.as_deref(),
            path_opt,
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
        // The lists in the user's own configuration, as opposed to those of the system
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
        let mime_icon_cache = mime_icon::MIME_ICON_CACHE.lock().unwrap();
        let shared_mime_info = &mime_icon_cache.shared_mime_info;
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

    fn get_default_terminal(&self) -> Option<String> {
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

    pub fn terminal(&self) -> Option<&Arc<MimeApp>> {
        //TODO: consider rules in https://github.com/Vladimir-csp/xdg-terminal-exec
        // The current approach works but might not adhere to the spec (yet)

        // Look for and return preferred terminals
        //TODO: fallback order beyond cosmic-term?

        let mut preference_order = vec!["com.system76.CosmicTerm".to_string()];

        if let Some(id) = self.get_default_terminal() {
            preference_order.insert(0, id);
        }

        for id in &preference_order {
            for terminal in &self.terminals {
                if &terminal.id == id {
                    return Some(terminal);
                }
            }
        }

        // Return whatever was the first terminal found
        self.terminals.first()
    }

    /// Launches `app` for `path` using `spawn` and, only if that succeeded and `make_default` is
    /// set, makes `app` the default for `mime` through [`Self::set_default`].
    pub fn open_with(
        &mut self,
        app: &MimeApp,
        mime: &Mime,
        path: &Path,
        make_default: bool,
        spawn: impl FnOnce(&mut process::Command) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut command = app
            .command(&[path])
            .and_then(|commands| commands.into_iter().next())
            .ok_or_else(|| io::Error::other("failed to get command"))?;
        spawn(&mut command)?;
        if make_default {
            //TODO: this will block for a few ms, run in background?
            self.set_default(mime.clone(), app.id.clone());
        }
        Ok(())
    }

    #[cfg(not(feature = "desktop"))]
    pub fn set_default(&mut self, mime: Mime, id: String) {
        log::warn!(
            "failed to set default handler for {mime:?} to {id:?}: desktop feature not enabled"
        );
    }

    #[cfg(feature = "desktop")]
    pub fn set_default(&mut self, mime: Mime, mut id: String) {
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

        let suffix = ".desktop";
        if !id.ends_with(suffix) {
            id.push_str(suffix);
        }
        let string = with_default_app(&text, &mime, &id);
        match fs::write(&path, string) {
            Ok(()) => {
                self.reload();
            }
            Err(err) => {
                log::warn!("failed to write {}: {}", path.display(), err);
            }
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
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::process::Command;
    use std::{fs, io};

    pub(crate) const SEED: &str = "# my own comment\n[Added Associations]\ntext/plain=other.desktop;\n\n\
                        [Default Applications]\napplication/pdf=viewer.desktop\n";

    /// Marks the child process and names its scratch directory.
    const ROOT_VAR: &str = "ASTROFARER_TEST_XDG_ROOT";
    /// Part of the name of every scenario that only runs in the child.
    const CHILD_FILTER: &str = "sandboxed_child_";

    /// Runs the scenarios in one child process and fails unless exactly `expected` of them
    /// passed.
    pub(crate) fn run_child_scenarios(expected: usize) {
        let root = tempfile::tempdir().unwrap();
        // Where a scenario can stand in for programs found on the PATH
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(root.path().join("bin")).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--test-threads=1", "--nocapture", CHILD_FILTER])
            .env(ROOT_VAR, root.path())
            .env("PATH", path)
            .env("XDG_CONFIG_HOME", root.path().join("config-home"))
            .env("XDG_CONFIG_DIRS", root.path().join("config-dirs"))
            .env("XDG_DATA_HOME", root.path().join("data-home"))
            .env("XDG_DATA_DIRS", root.path().join("data-dirs"))
            .env("TMPDIR", root.path())
            .env_remove("XDG_CURRENT_DESKTOP")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let summary = format!("test result: ok. {expected} passed; 0 failed;");
        assert!(
            output.status.success() && stdout.contains(&summary),
            "child failed:\n{stdout}\n{stderr}"
        );
    }

    /// The child's private XDG directories: a config home holding a seeded `mimeapps.list` and
    /// a data home holding only the applications a scenario installs.
    pub(crate) struct Sandbox {
        root: PathBuf,
    }

    impl Sandbox {
        /// The sandbox, reset for a new scenario, or `None` outside the child process.
        pub(crate) fn new() -> Option<Self> {
            let root = PathBuf::from(std::env::var_os(ROOT_VAR)?);
            // Refuse to run against anything but the private directories
            for name in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
                let dir = std::env::var_os(name).map(PathBuf::from);
                assert!(
                    dir.is_some_and(|dir| dir.starts_with(&root)),
                    "{name} is outside the sandbox"
                );
            }
            let sandbox = Self { root };

            fs::create_dir_all(sandbox.root.join("config-home")).unwrap();
            fs::write(sandbox.list_path(), SEED).unwrap();
            for dir in [sandbox.applications(), sandbox.root.join("config-dirs")] {
                if let Err(err) = fs::remove_dir_all(dir) {
                    assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
                }
            }
            // The MIME database of the child: a log is a kind of plain text, a TGZ of gzip,
            // and packages are built on archive formats
            let mime = sandbox.root.join("data-dirs").join("mime");
            fs::create_dir_all(&mime).unwrap();
            fs::write(
                mime.join("subclasses"),
                "text/x-log text/plain\napplication/x-compressed-tar application/gzip\n\
                 application/x-rpm application/x-cpio\n\
                 application/x-source-rpm application/x-rpm\n\
                 application/vnd.debian.binary-package application/x-archive\n",
            )
            .unwrap();
            fs::write(
                mime.join("aliases"),
                "application/x-deb application/vnd.debian.binary-package\n",
            )
            .unwrap();
            fs::write(
                mime.join("globs2"),
                "50:application/zip:*.zip\n50:application/x-compressed-tar:*.tar.gz\n\
                 50:application/x-rpm:*.rpm\n50:application/x-source-rpm:*.src.rpm\n\
                 50:application/vnd.debian.binary-package:*.deb\n",
            )
            .unwrap();

            Some(sandbox)
        }

        /// Installs an application declaring `mime_types`, a `;` separated list.
        pub(crate) fn install_app(&self, id: &str, mime_types: &str) {
            self.install_command(id, &format!("/usr/bin/{id} %f"), mime_types);
        }

        /// Like [`Self::install_app`], running `exec`.
        pub(crate) fn install_command(&self, id: &str, exec: &str, mime_types: &str) {
            self.install_entry(id, exec, mime_types, "");
        }

        /// Like [`Self::install_command`], in the `;` separated `categories`.
        pub(crate) fn install_entry(
            &self,
            id: &str,
            exec: &str,
            mime_types: &str,
            categories: &str,
        ) {
            let applications = self.applications();
            fs::create_dir_all(&applications).unwrap();
            let entry = format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec={exec}\n\
                 MimeType={mime_types}\nCategories={categories}\n"
            );
            fs::write(applications.join(format!("{id}.desktop")), entry).unwrap();
        }

        /// Writes the system's `mimeapps.list`, as a distribution would.
        pub(crate) fn system_list(&self, text: &str) {
            let dir = self.root.join("config-dirs");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("mimeapps.list"), text).unwrap();
        }

        /// The directory removed when the child ends.
        pub(crate) fn root(&self) -> &std::path::Path {
            &self.root
        }

        pub(crate) fn list(&self) -> String {
            fs::read_to_string(self.list_path()).unwrap()
        }

        fn list_path(&self) -> PathBuf {
            self.root.join("config-home").join("mimeapps.list")
        }

        fn applications(&self) -> PathBuf {
            self.root.join("data-home").join("applications")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::exec_to_command;

    #[test]
    fn keys_within_words() {
        let exec = "/usr/bin/foo --option=%f";
        let paths = ["file1"];
        let commands = exec_to_command(exec, "keys_within_words", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
        assert_eq!(
            "--option=file1",
            command.get_args().next().unwrap().to_str().unwrap()
        );
    }

    #[test]
    fn no_path_f_field_code() {
        let exec = "/usr/bin/foo %f";
        let paths: [&str; 0] = [];
        let commands = exec_to_command(exec, "no_path_f_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
        assert_eq!(0, command.get_args().len());
    }

    #[test]
    fn one_path_f_field_code() {
        let exec = "/usr/bin/foo %f";
        let paths = ["file1"];
        let commands = exec_to_command(exec, "one_path_f_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
        assert_eq!(
            "file1",
            command.get_args().next().unwrap().to_str().unwrap()
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn one_path_F_field_code() {
        let exec = "/usr/bin/cosmic-term -w %F";
        let paths = ["/home/user"];
        let commands = exec_to_command(exec, "one_path_F_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();
        let mut args = command.get_args();

        assert_eq!(
            "/usr/bin/cosmic-term",
            command.get_program().to_str().unwrap()
        );
        assert_eq!("-w", args.next().unwrap().to_str().unwrap());
        assert_eq!(paths[0], args.next().unwrap().to_str().unwrap());
    }

    #[test]
    fn one_path_u_field_code() {
        let exec = "/usr/bin/cosmic-term -w %u";
        let paths = ["/home/user"];
        let commands = exec_to_command(exec, "one_path_u_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();
        let mut args = command.get_args();

        assert_eq!(
            "/usr/bin/cosmic-term",
            command.get_program().to_str().unwrap()
        );
        assert_eq!("-w", args.next().unwrap().to_str().unwrap());
        assert_eq!(paths[0], args.next().unwrap().to_str().unwrap());
    }

    #[test]
    #[allow(non_snake_case)]
    fn one_path_U_field_code() {
        let exec = "/usr/bin/rmrfbye %U";
        let paths = ["/"];
        let commands = exec_to_command(exec, "one_path_U_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!("/usr/bin/rmrfbye", command.get_program().to_str().unwrap());
        assert_eq!("/", command.get_args().next().unwrap().to_str().unwrap());
    }

    #[test]
    fn mult_path_f_field_code() {
        let exec = "/usr/games/ppsspp %f";
        let paths = [
            "/usr/share/games/psp/miku.iso",
            "/usr/share/games/psp/eternia.iso",
        ];
        let commands = exec_to_command(exec, "mult_path_f_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(paths.len(), commands.len());
        for (command, path) in commands.into_iter().zip(paths.iter()) {
            assert_eq!("/usr/games/ppsspp", command.get_program().to_str().unwrap());

            assert_eq!(1, command.get_args().len());
            let command_path = command.get_args().next().unwrap();
            assert_eq!(*path, command_path.to_str().unwrap());
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn mult_path_F_field_code() {
        let exec = "/usr/games/gzdoom %F";
        let paths = [
            "/usr/share/games/doom2/hr.wad",
            "/usr/share/games/doom2/hrmus.wad",
        ];
        let commands = exec_to_command(exec, "mult_path_F_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!("/usr/games/gzdoom", command.get_program().to_str().unwrap());
        assert!(
            paths
                .iter()
                .zip(command.get_args())
                .all(|(&expected, actual)| expected == actual.to_string_lossy())
        );
    }

    #[test]
    fn mult_path_u_field_code() {
        let exec = "/usr/bin/cosmic_browser %u";
        let paths = [
            "file:///home/josh/Books/osstep.pdf",
            "https://redox-os.org/",
            "https://system76.com/",
        ];
        let commands = exec_to_command(exec, "mult_path_u_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(paths.len(), commands.len());
        for (command, path) in commands.into_iter().zip(paths.iter()) {
            assert_eq!(
                "/usr/bin/cosmic_browser",
                command.get_program().to_str().unwrap()
            );

            assert_eq!(1, command.get_args().len());
            let command_path = command.get_args().next().unwrap();
            assert_eq!(*path, command_path.to_str().unwrap());
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn mult_path_U_field_code() {
        let exec = "/usr/bin/mpv %U";
        let paths = [
            "frieren01.mkv",
            "rtmp://example.org/this/video/doesnt/exist.avi",
        ];
        let commands = exec_to_command(exec, "mult_path_U_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();
        assert_eq!(paths.len(), command.get_args().count());

        assert_eq!("/usr/bin/mpv", command.get_program().to_str().unwrap());
        assert!(
            paths
                .iter()
                .zip(command.get_args())
                .all(|(&expected, actual)| expected == actual.to_string_lossy())
        );
    }

    #[test]
    fn flatpak_style_exec() {
        // Tests args before field codes
        let exec = "/usr/bin/flatpak run --branch=stable --command=ferris --file-forwarding org.joshfake.ferris @@u %U";
        let args = [
            "run",
            "--branch=stable",
            "--command=ferris",
            "--file-forwarding",
            "org.joshfake.ferris",
            "@@u",
        ];
        let paths = ["file1.rs", "file2.rs"];
        let commands = exec_to_command(exec, "flatpak_style_exec", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();
        assert_eq!(args.len() + paths.len(), command.get_args().count());

        assert_eq!("/usr/bin/flatpak", command.get_program().to_str().unwrap());
        assert!(
            args.iter()
                .chain(paths.iter())
                .zip(command.get_args())
                .all(|(&expected, actual)| expected == actual.to_string_lossy())
        );
    }

    #[test]
    fn multiple_field_codes() {
        // Tests that only one field code is used rather than passing paths to each field code
        let exec = "/usr/games/roguelike %U %f";
        let paths = [
            "file:///usr/share/games/roguelike/mods/mod1",
            "file:///usr/share/games/roguelike/mods/mod2",
        ];
        let commands = exec_to_command(exec, "multiple_field_codes", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();

        assert_eq!(
            "/usr/games/roguelike",
            command.get_program().to_str().unwrap()
        );
        assert!(
            paths
                .iter()
                .zip(command.get_args())
                .all(|(&expected, actual)| expected == actual.to_string_lossy())
        );
    }

    #[test]
    fn sandwiched_field_code() {
        // Tests that arguments before and after the field code works
        // (Borrowed from KDE because someone had this exact line in an issue)
        let exec = "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=okular --file-forwarding org.kde.okular @@u %U @@";
        let args_leading = [
            "run",
            "--branch=stable",
            "--arch=x86_64",
            "--command=okular",
            "--file-forwarding",
            "org.kde.okular",
            "@@u",
        ];
        let paths = ["rust_game_dev.pdf", "superhero_ferris.epub"];
        let args_trailing = ["@@"];
        let commands = exec_to_command(exec, "sandwiched_field_code", None, &paths)
            .expect("Should parse valid exec");

        assert_eq!(1, commands.len());
        let command = commands.first().unwrap();
        assert_eq!(
            args_leading.len() + paths.len() + args_trailing.len(),
            command.get_args().len()
        );

        assert_eq!("/usr/bin/flatpak", command.get_program().to_str().unwrap());
        assert!(
            args_leading
                .iter()
                .chain(paths.iter())
                .chain(args_trailing.iter())
                .zip(command.get_args())
                .all(|(&expected, actual)| expected == actual.to_string_lossy())
        );
    }

    #[test]
    fn default_app_edit_keeps_everything_else() {
        let mime: super::Mime = "image/png".parse().unwrap();
        let text = "# c\n[Default Applications]\nimage/png=a.desktop;\ntext/x=b.desktop;\n\n[Added Associations]\nimage/png=z.desktop;\n";
        assert_eq!(
            super::with_default_app(text, &mime, "n.desktop"),
            text.replace("image/png=a.desktop;", "image/png=n.desktop;")
        );
        let text = "[Default Applications]\ntext/x=b.desktop;\n\n[Added Associations]\n";
        assert_eq!(
            super::with_default_app(text, &mime, "n.desktop"),
            "[Default Applications]\ntext/x=b.desktop;\nimage/png=n.desktop;\n\n[Added Associations]\n"
        );
        assert_eq!(
            super::with_default_app("", &mime, "n.desktop"),
            "[Default Applications]\nimage/png=n.desktop;\n"
        );
    }

    #[test]
    fn mime_comment_is_the_untranslated_description() {
        let xml = r#"<mime-type type="image/png"><comment>PNG image</comment>
            <comment xml:lang="de">PNG-Bild</comment></mime-type>"#;
        assert_eq!(super::xml_comment(xml).as_deref(), Some("PNG image"));
        assert_eq!(super::xml_comment("<mime-type/>"), None);
    }

    #[cfg(feature = "desktop")]
    mod open_with {
        use super::super::test_support::{SEED, Sandbox, run_child_scenarios};
        use super::super::{Mime, MimeApp, MimeAppCache};
        use std::cell::Cell;
        use std::io;
        use std::path::Path;

        fn app() -> MimeApp {
            MimeApp::for_test("viewer-two", "Viewer Two", &[])
        }

        fn cache() -> MimeAppCache {
            MimeAppCache::for_test(Vec::new())
        }

        fn png() -> Mime {
            "image/png".parse().unwrap()
        }

        /// Runs every `sandboxed_child_` scenario, here and in `app`.
        #[test]
        fn open_with_scenarios_pass_with_private_xdg_directories() {
            run_child_scenarios(12);
        }

        #[test]
        #[ignore = "runs only in the child process that its parent test starts"]
        fn sandboxed_child_checkbox_on_writes_default_and_keeps_the_rest() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            let launched = Cell::new(false);
            cache()
                .open_with(&app(), &png(), Path::new("a.png"), true, |command| {
                    assert_eq!(command.get_program(), "/usr/bin/viewer-two");
                    launched.set(true);
                    Ok(())
                })
                .unwrap();
            assert!(launched.get());
            let list = sandbox.list();
            assert!(list.contains("image/png=viewer-two.desktop"), "{list}");
            assert!(list.contains("# my own comment"), "{list}");
            assert!(list.contains("text/plain=other.desktop;"), "{list}");
            assert!(list.contains("application/pdf=viewer.desktop"), "{list}");
        }

        #[test]
        #[ignore = "runs only in the child process that its parent test starts"]
        fn sandboxed_child_checkbox_off_writes_nothing() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            cache()
                .open_with(&app(), &png(), Path::new("a.png"), false, |_| Ok(()))
                .unwrap();
            assert_eq!(sandbox.list(), SEED);
        }

        /// Applications as installed on a system: viewers for PNG and plain text, and one
        /// that declares no type at all.
        fn installed() -> Option<Sandbox> {
            let sandbox = Sandbox::new()?;
            sandbox.install_app("image-viewer", "image/png;");
            sandbox.install_app("text-editor", "text/plain;");
            sandbox.install_app("chosen", "");
            Some(sandbox)
        }

        /// Chooses "chosen" with the checkbox on, then checks what double click (the first
        /// cached app) and the details pane dropdown (the position of the default) read, both
        /// in the running cache and in a fresh one, as after a restart.
        fn assert_becomes_default(mime: &Mime) {
            let mut cache = MimeAppCache::new();
            let chosen = cache
                .apps()
                .iter()
                .find(|app| app.id == "chosen")
                .cloned()
                .expect("fixture app");
            cache
                .open_with(&chosen, mime, Path::new("file"), true, |_| Ok(()))
                .unwrap();

            for cache in [cache, MimeAppCache::new()] {
                let first = cache.get(mime).first().expect("an app for the type");
                assert_eq!(first.id, "chosen");
                assert!(first.is_default(mime));
                let dropdown = cache.get_apps_for_mime(mime, false);
                assert_eq!(
                    dropdown.iter().position(|(app, _)| app.is_default(mime)),
                    Some(0)
                );
            }
        }

        #[test]
        #[ignore = "runs only in the child process that its parent test starts"]
        fn sandboxed_child_new_default_is_used_for_a_declared_type() {
            let Some(_sandbox) = installed() else {
                return;
            };
            assert_eq!(MimeAppCache::new().get(&png())[0].id, "image-viewer");
            assert_becomes_default(&png());
        }

        #[test]
        #[ignore = "runs only in the child process that its parent test starts"]
        fn sandboxed_child_new_default_is_used_for_a_type_no_app_declares() {
            let Some(_sandbox) = installed() else {
                return;
            };
            // A subtype of text/plain that none of the fixtures lists
            let log: Mime = "text/x-log".parse().unwrap();
            assert!(
                crate::mime_icon::parent_mime_types(&log)
                    .is_some_and(|parents| parents.contains(&mime_guess::mime::TEXT_PLAIN))
            );
            assert!(MimeAppCache::new().get(&log).is_empty());
            assert_becomes_default(&log);
        }

        #[test]
        #[ignore = "runs only in the child process that its parent test starts"]
        fn sandboxed_child_failed_launch_writes_nothing() {
            let Some(sandbox) = Sandbox::new() else {
                return;
            };
            let result = cache().open_with(&app(), &png(), Path::new("a.png"), true, |_| {
                Err(io::Error::other("no such program"))
            });
            assert!(result.is_err());
            assert_eq!(sandbox.list(), SEED);

            let mut broken = app();
            broken.exec = None;
            let result = cache().open_with(&broken, &png(), Path::new("a.png"), true, |_| Ok(()));
            assert!(result.is_err());
            assert_eq!(sandbox.list(), SEED);
        }
    }
}
