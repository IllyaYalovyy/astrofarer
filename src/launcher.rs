// SPDX-License-Identifier: GPL-3.0-only

//! Launcher files (`.desktop`), which run a command when they are opened.

use crate::mime_app;
use crate::regular_file;
use crate::spawn_detached::spawn_detached;
use cosmic::desktop::fde::{DesktopEntry, get_languages_from_env};
use std::path::{Path, PathBuf};
use std::{fs, io, process};

/// Larger files are not read as launchers. Those with many translations have about 100 KB.
const MAX_BYTES: u64 = 1000 * 1000;

/// Reads the launcher at `path`, if it is a regular file of at most [`MAX_BYTES`].
pub fn read_entry<L: AsRef<str>>(
    path: &Path,
    locales: Option<&[L]>,
) -> Result<DesktopEntry, String> {
    let data = regular_file::read(path, MAX_BYTES).map_err(|err| err.to_string())?;
    let text = str::from_utf8(&data).map_err(|err| err.to_string())?;
    DesktopEntry::from_str(path, text, locales).map_err(|err| err.to_string())
}

/// Whether the launcher at `path` lies in an applications folder of the system or the user, or
/// below one. Any other may come from a download or an archive: it must not choose how it is
/// listed, nor start its command without a question. A link counts by where it lies itself.
pub fn is_trusted(path: &Path) -> bool {
    let Some(folder) = path.parent().and_then(|dir| fs::canonicalize(dir).ok()) else {
        return false;
    };
    let base_dirs = xdg::BaseDirectories::new();
    base_dirs
        .get_data_home()
        .into_iter()
        .chain(base_dirs.get_data_dirs())
        .filter_map(|dir| fs::canonicalize(dir.join("applications")).ok())
        .any(|applications| folder.starts_with(applications))
}

/// The command of a launcher, as it was when the file was read.
#[derive(Clone, Debug)]
pub struct Launcher {
    path: PathBuf,
    /// The program and its arguments
    words: Vec<std::ffi::OsString>,
    working_dir: Option<PathBuf>,
}

impl Launcher {
    /// Reads the launcher at `path`. The error says why it has no command to run.
    pub fn read(path: &Path) -> Result<Self, String> {
        let entry = read_entry::<&str>(path, None)?;
        let exec = entry.exec().ok_or("missing Desktop Entry/Exec")?;
        let name = entry.name(&get_languages_from_env());
        let command = mime_app::exec_to_command(
            exec,
            name.as_deref().unwrap_or_default(),
            Some(path),
            &[] as &[&str; 0],
            None,
        )
        .and_then(|commands| commands.into_iter().next())
        .ok_or("invalid Desktop Entry/Exec")?;
        Ok(Self {
            path: path.to_path_buf(),
            words: std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(ToOwned::to_owned)
                .collect(),
            working_dir: entry.desktop_entry("Path").map(PathBuf::from),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The real name of the file.
    pub fn file_name(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        reveal(&name.to_string_lossy())
    }

    /// The command, quoted as in a shell.
    pub fn command_line(&self) -> String {
        let words: Vec<_> = self
            .words
            .iter()
            .map(|word| word.to_string_lossy())
            .collect();
        let line = shlex::Quoter::new()
            .allow_nul(true)
            .join(words.iter().map(AsRef::as_ref))
            .unwrap_or_else(|_| words.join(" "));
        reveal(&line)
    }

    pub fn start(&self) -> io::Result<()> {
        let mut command = process::Command::new(&self.words[0]);
        command.args(&self.words[1..]);
        if let Some(dir) = &self.working_dir {
            command.current_dir(dir);
        }
        spawn_detached(&mut command)
    }
}

/// `text` with escapes for the characters that would break its line, or that are invisible and
/// can reorder it: "\u{202e}fdp.desktop" would read "potksed.pdf".
fn reveal(text: &str) -> String {
    let mut revealed = String::with_capacity(text.len());
    for char in text.chars() {
        if char.is_control()
            || matches!(char, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            revealed.extend(char.escape_default());
        } else {
            revealed.push(char);
        }
    }
    revealed
}
