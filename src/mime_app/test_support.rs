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
        // and packages are built on archive formats. Programs and ZIPs are known by content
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
                 50:application/vnd.debian.binary-package:*.deb\n\
                 50:application/x-desktop:*.desktop\n\
                 50:application/vnd.appimage:*.AppImage\n\
                 50:application/pdf:*.pdf\n\
                 50:application/vnd.openxmlformats-officedocument.wordprocessingml.document:*.docx\n",
        )
        .unwrap();
        fs::write(
            mime.join("magic"),
            b"MIME-Magic\0\n\
              [60:application/vnd.appimage]\n>8=\0\x03AI\x02\n\
              [50:application/x-executable]\n>0=\0\x04\x7fELF\n\
              [50:application/zip]\n>0=\0\x04PK\x03\x04\n",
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
    pub(crate) fn install_entry(&self, id: &str, exec: &str, mime_types: &str, categories: &str) {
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
