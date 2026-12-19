//! Git badges: which files of a shown folder changed since the last commit, and which
//! Git does not track.
//!
//! The status is read with libgit2 and not with the `git` program. A repository can
//! configure commands that `git status` runs (hooks, filters, file system monitors), and
//! opening a folder must run none of them; libgit2 cannot run any. The index is only read.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use cosmic::iced::widget::{container, stack};
use cosmic::iced::{Background, Border, Length, alignment};
use cosmic::{Element, Theme, theme, widget};
use git2::{ErrorCode, Repository, RepositoryOpenFlags, Status, StatusOptions};
use rustc_hash::FxHashMap;

use crate::fl;
use crate::item::FsKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitBadge {
    /// Tracked, and not as in the last commit, staged or not.
    Modified,
    Untracked,
}

/// The badges of files by their full path. Files without one are unchanged or ignored,
/// or nothing is known about them.
pub type GitBadges = FxHashMap<PathBuf, GitBadge>;

impl GitBadge {
    fn new(status: Status) -> Option<Self> {
        // First, for a file that was removed from the index but kept on disk
        if status.is_wt_new() {
            return Some(Self::Untracked);
        }
        let modified = Status::INDEX_NEW
            | Status::INDEX_MODIFIED
            | Status::INDEX_TYPECHANGE
            | Status::WT_MODIFIED
            | Status::WT_TYPECHANGE
            | Status::CONFLICTED;
        status.intersects(modified).then_some(Self::Modified)
    }

    /// The letter that `git status` uses too.
    const fn letter(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Untracked => "?",
        }
    }

    /// The badge in words, for tooltips.
    pub fn description(self) -> String {
        match self {
            Self::Modified => fl!("git-modified"),
            Self::Untracked => fl!("git-untracked"),
        }
    }

    /// A disc for modified and a square for untracked files, so that shape, letter and
    /// color all tell them apart.
    fn style(self, theme: &Theme, size: f32) -> container::Style {
        let cosmic = theme.cosmic();
        let (colors, radius) = match self {
            Self::Modified => (&cosmic.warning, size / 2.0),
            Self::Untracked => (&cosmic.success, size / 6.0),
        };
        container::Style {
            text_color: Some(colors.on.into()),
            background: Some(Background::Color(colors.base.into())),
            // Sets the badge off from a thumbnail of the same color
            border: Border {
                color: cosmic.bg_color().into(),
                width: 1.0,
                radius: radius.into(),
            },
            ..container::Style::default()
        }
    }
}

/// `icon`, which is `icon_size` wide and high, with `badge` in its lower right corner.
pub fn with_badge<'a, Message: 'a>(
    icon: widget::Icon,
    icon_size: u16,
    badge: Option<GitBadge>,
) -> Element<'a, Message> {
    let Some(badge) = badge else {
        return icon.into();
    };
    let size = (f32::from(icon_size) * 0.4).clamp(14.0, 28.0);
    let letter = widget::text(badge.letter())
        .size(size * 0.7)
        .line_height(cosmic::iced::widget::text::LineHeight::Relative(1.0))
        .font(cosmic::font::bold());
    let badge_view =
        widget::container(letter)
            .center(Length::Fixed(size))
            .class(theme::Container::custom(move |theme| {
                badge.style(theme, size)
            }));
    let icon_size = Length::Fixed(f32::from(icon_size));
    let corner = widget::container(badge_view)
        .width(icon_size)
        .height(icon_size)
        .align_x(alignment::Horizontal::Right)
        .align_y(alignment::Vertical::Bottom);
    stack![icon, corner].into()
}

/// Reads the badges of the files directly in `folders`, whose paths are canonical. Each
/// repository is read once, however many of the folders are in it. Blocks on the disk.
pub fn read_badges(folders: &[PathBuf]) -> GitBadges {
    let mut repositories = BTreeMap::new();
    for folder in folders {
        if let Some((root, repository)) = open(folder) {
            repositories
                .entry(root)
                .or_insert_with(|| (repository, Vec::new()))
                .1
                .push(folder.as_path());
        }
    }

    let mut badges = GitBadges::default();
    for (root, (repository, folders)) in repositories {
        match read_repository(&root, &repository, &folders) {
            Ok(read) => badges.extend(read),
            Err(err) => log::warn!("failed to read git status of {}: {err}", root.display()),
        }
    }
    badges
}

/// The repository whose working tree holds the local `folder`, with the root of that tree.
fn open(folder: &Path) -> Option<(PathBuf, Repository)> {
    if FsKind::new(&fs::metadata(folder).ok()?) != FsKind::Local {
        return None;
    }
    // Looks in the parent folders too, up to the mount point as `git` does
    let none: [&Path; 0] = [];
    let repository = Repository::open_ext(folder, RepositoryOpenFlags::empty(), none)
        .inspect_err(|err| {
            if err.code() != ErrorCode::NotFound {
                log::warn!("no git status for {}: {err}", folder.display());
            }
        })
        .ok()?;
    let root = fs::canonicalize(repository.workdir()?).ok()?;
    folder.starts_with(&root).then_some((root, repository))
}

fn read_repository(
    root: &Path,
    repository: &Repository,
    folders: &[&Path],
) -> Result<GitBadges, git2::Error> {
    let index = repository.index()?;
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .exclude_submodules(true)
        .disable_pathspec_match(true);
    // Naming each file keeps libgit2 out of the folders below
    let mut any = false;
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // One tracked file that cannot be opened to compare it would fail all the others
            let incomparable = kind.is_file()
                && !crate::can_access(&path, libc::R_OK)
                && index.get_path(relative, 0).is_some();
            if kind.is_dir() || incomparable {
                continue;
            }
            options.pathspec(relative);
            any = true;
        }
    }
    if !any {
        // Without names the status would be that of the whole working tree
        return Ok(GitBadges::default());
    }

    let statuses = repository.statuses(Some(&mut options))?;
    Ok(statuses
        .iter()
        .filter_map(|entry| {
            let path = root.join(OsStr::from_bytes(entry.path_bytes()));
            Some((path, GitBadge::new(entry.status())?))
        })
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::process::Command;

    /// Runs the real `git` in `dir`, apart from the settings of the user.
    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .expect("git is installed");
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A repository with a commit: `same`, `edited` and the file `sub/inner`, with `*.log`
    /// ignored. After it `edited` and `sub/inner` were changed, and `new`, `a.log`,
    /// `sub/fresh` and `loose/deep/file` were created.
    pub(crate) fn repository() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        git(&root, &["init", "--quiet"]);
        fs::create_dir(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("loose/deep")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        for file in ["same", "edited", "sub/inner"] {
            fs::write(root.join(file), "first\n").unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "first"]);
        for file in [
            "edited",
            "sub/inner",
            "new",
            "a.log",
            "sub/fresh",
            "loose/deep/file",
        ] {
            fs::write(root.join(file), "second\n").unwrap();
        }
        (dir, root)
    }

    /// The badges of the files directly in `folder`, by name.
    fn badges(folder: &Path) -> Vec<(String, GitBadge)> {
        let mut badges: Vec<_> = read_badges(&[folder.to_path_buf()])
            .into_iter()
            .map(|(path, badge)| {
                assert_eq!(path.parent(), Some(folder));
                let name = path.file_name().unwrap().to_str().unwrap();
                (name.to_owned(), badge)
            })
            .collect();
        badges.sort_by(|a, b| a.0.cmp(&b.0));
        badges
    }

    fn named(expected: &[(&str, GitBadge)]) -> Vec<(String, GitBadge)> {
        let owned = expected
            .iter()
            .map(|(name, badge)| ((*name).into(), *badge));
        owned.collect()
    }

    #[test]
    fn badges_follow_the_work_on_files() {
        use GitBadge::{Modified, Untracked};
        let (_dir, root) = repository();
        let sub = root.join("sub");
        let both = named(&[("edited", Modified), ("new", Untracked)]);
        assert_eq!(badges(&root), both);
        assert_eq!(
            badges(&sub),
            named(&[("fresh", Untracked), ("inner", Modified)])
        );
        // Nothing in this folder is tracked, so `git status` names only the top one
        assert_eq!(
            badges(&root.join("loose/deep")),
            named(&[("file", Untracked)])
        );

        git(&root, &["add", "edited"]);
        assert_eq!(badges(&root), both, "staging is not committing");
        git(&root, &["add", "new"]);
        assert_eq!(
            badges(&root),
            named(&[("edited", Modified), ("new", Modified)]),
            "a staged new file is tracked"
        );

        git(&root, &["commit", "--quiet", "-m", "second"]);
        assert_eq!(badges(&root), []);
        git(&root, &["restore", "sub/inner"]);
        assert_eq!(badges(&sub), named(&[("fresh", Untracked)]));

        // Removed from the index, but kept on disk
        git(&root, &["rm", "--quiet", "--cached", "same"]);
        assert_eq!(badges(&root), named(&[("same", Untracked)]));
    }

    #[test]
    fn names_that_look_like_patterns_are_taken_literally() {
        let (_dir, root) = repository();
        let names = ["!new", ":new", "*", "[a]", "with space", "übung"];
        for name in names {
            fs::write(root.join("sub").join(name), "new").unwrap();
        }
        let found = badges(&root.join("sub"));
        for name in names {
            assert!(
                found.contains(&(name.into(), GitBadge::Untracked)),
                "{name}"
            );
        }
        assert_eq!(found.len(), names.len() + 2);
    }

    #[test]
    fn there_are_no_badges_without_a_status() {
        let plain = tempfile::tempdir().unwrap();
        fs::write(plain.path().join("file"), "text").unwrap();
        assert_eq!(read_badges(&[plain.path().to_path_buf()]).len(), 0);
        assert_eq!(read_badges(&[plain.path().join("missing")]).len(), 0);

        let (_dir, root) = repository();
        assert_eq!(badges(&root.join(".git")), []);
        // A broken repository does not take the badges of the others away
        let (_broken_dir, broken) = repository();
        fs::write(broken.join(".git/index"), "not an index").unwrap();
        let read = read_badges(&[broken, root.clone()]);
        assert_eq!(read.get(&root.join("new")), Some(&GitBadge::Untracked));
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn a_file_that_cannot_be_opened_does_not_hide_the_others() {
        let (_dir, root) = repository();
        // Of the same size, so only reading it would tell whether it changed
        let locked = root.join("same");
        fs::write(&locked, "other\n").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let read = read_badges(std::slice::from_ref(&root));
        assert_eq!(read.get(&root.join("edited")), Some(&GitBadge::Modified));
        assert_eq!(read.get(&root.join("new")), Some(&GitBadge::Untracked));
    }

    /// Every file below `dir` with its contents, inode and times.
    fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, [i64; 5])> {
        let mut files: Vec<_> = walkdir::WalkDir::new(dir)
            .into_iter()
            .map(|entry| entry.unwrap())
            .map(|entry| {
                let meta = entry.metadata().unwrap();
                let contents = fs::read(entry.path()).unwrap_or_default();
                let times = [
                    meta.ino() as i64,
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                ];
                (entry.into_path(), contents, times)
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn reading_runs_no_configured_command_and_writes_nothing() {
        let (_dir, root) = repository();
        let outside = tempfile::tempdir().unwrap();
        let ran = outside.path().join("ran");
        let script = outside.path().join("post-index-change");
        fs::write(
            &script,
            format!("#!/bin/sh\necho ran >> '{}'\ncat\n", ran.display()),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join(".gitattributes"), "* filter=trap\n").unwrap();
        git(&root, &["add", ".gitattributes"]);
        for (key, value) in [
            ("core.fsmonitor", &script),
            ("core.hooksPath", &outside.path().to_path_buf()),
            ("filter.trap.clean", &script),
        ] {
            git(&root, &["config", key, value.to_str().unwrap()]);
        }
        // Its contents have to be compared, which is when `git` runs the filter
        fs::write(root.join("same"), "other\n").unwrap();
        fs::write(root.join("sub/inner"), "staged\n").unwrap();

        let before = snapshot(&root);
        let read = read_badges(&[root.clone(), root.join("sub")]);
        assert_eq!(read.get(&root.join("same")), Some(&GitBadge::Modified));
        assert_eq!(read.get(&root.join("new")), Some(&GitBadge::Untracked));
        assert!(!ran.exists(), "a configured command ran");
        assert!(snapshot(&root) == before, "the working tree changed");

        git(&root, &["status"]);
        assert!(ran.exists(), "the trap does not work");
    }
}
