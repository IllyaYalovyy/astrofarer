// SPDX-License-Identifier: GPL-3.0-only

//! What the About page and `--version` say about this build.

use cosmic::widget::{about::About, icon};

use crate::fl;

const REPOSITORY_URL: &str = "https://github.com/IllyaYalovyy/astrofarer";
const SUPPORT_URL: &str = "https://github.com/IllyaYalovyy/astrofarer/issues";
const UPSTREAM_URL: &str = "https://github.com/pop-os/cosmic-files";
// Public address that GitHub gives the author's commits; About turns it into a mailto: link
const AUTHOR_EMAIL: &str = "1623643+IllyaYalovyy@users.noreply.github.com";
const UPSTREAM_EMAIL: &str = "info@system76.com";
const COPYRIGHT: &str = "Copyright © System76 (COSMIC Files); \
    Copyright © the Astrofarer contributors (changes in this fork)";

/// Git identity of the source a build was made from, as seen by `build.rs`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GitIdentity<'a> {
    /// Abbreviated commit hash
    pub hash: &'a str,
    /// Commit date, `YYYY-MM-DD`
    pub date: &'a str,
    /// Whether the working tree had uncommitted changes
    pub dirty: bool,
}

/// The one place that composes the version text of this build: the package version followed by
/// the build identity in parentheses.
///
/// A non-empty `override_id` (`ASTROFARER_BUILD_ID` at build time) is the identity as it is;
/// otherwise the Git identity gives `astrofarer <hash>[-dirty], <date>`; with neither, a build
/// from a vendored package shows only `astrofarer`.
pub fn version_string(
    package_version: &str,
    override_id: Option<&str>,
    git: Option<GitIdentity<'_>>,
) -> String {
    let override_id = override_id.map(str::trim).filter(|id| !id.is_empty());
    let id = match (override_id, git) {
        (Some(id), _) => id.to_string(),
        (None, Some(git)) => {
            let dirty = if git.dirty { "-dirty" } else { "" };
            format!("astrofarer {}{dirty}, {}", git.hash, git.date)
        }
        (None, None) => "astrofarer".to_string(),
    };
    format!("{package_version} ({id})")
}

/// Version text of this build, as set up by `build.rs`.
pub fn version() -> String {
    let git = match (
        option_env!("ASTROFARER_GIT_HASH"),
        option_env!("ASTROFARER_GIT_DATE"),
    ) {
        (Some(hash), Some(date)) => Some(GitIdentity {
            hash,
            date,
            dirty: option_env!("ASTROFARER_GIT_DIRTY").is_some(),
        }),
        _ => None,
    };
    version_string(
        env!("CARGO_PKG_VERSION"),
        option_env!("ASTROFARER_BUILD_ID"),
        git,
    )
}

/// Contents of the About page.
pub fn about(icon_name: &str) -> About {
    About::default()
        .name("Astrofarer")
        .icon(icon::from_name(icon_name))
        .version(version())
        .author("Illya Yalovyy")
        .comments(fl!("about-comment"))
        .copyright(COPYRIGHT)
        .license("GPL-3.0-only")
        .license_url("https://spdx.org/licenses/GPL-3.0-only")
        .developers([
            ("Illya Yalovyy (Astrofarer)", AUTHOR_EMAIL),
            ("System76 (COSMIC Files)", UPSTREAM_EMAIL),
        ])
        .links([
            (fl!("repository"), REPOSITORY_URL),
            (fl!("support"), SUPPORT_URL),
            (fl!("upstream-project"), UPSTREAM_URL),
        ])
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use cosmic::Application;

    use super::*;
    use crate::app::{App, Message};

    const GIT: GitIdentity<'static> = GitIdentity {
        hash: "3cf5a7e",
        date: "2026-11-24",
        dirty: false,
    };

    #[test]
    fn version_shows_git_identity() {
        assert_eq!(
            version_string("1.11.0", None, Some(GIT)),
            "1.11.0 (astrofarer 3cf5a7e, 2026-11-24)"
        );
        assert_eq!(
            version_string("1.11.0", None, Some(GitIdentity { dirty: true, ..GIT })),
            "1.11.0 (astrofarer 3cf5a7e-dirty, 2026-11-24)"
        );
    }

    #[test]
    fn version_override_replaces_git_identity() {
        assert_eq!(
            version_string("1.11.0", Some("astrofarer nightly 42"), Some(GIT)),
            "1.11.0 (astrofarer nightly 42)"
        );
        assert_eq!(
            version_string("1.11.0", Some("packaged 7"), None),
            "1.11.0 (packaged 7)"
        );
        // An empty override is the same as none
        assert_eq!(
            version_string("1.11.0", Some(" "), Some(GIT)),
            "1.11.0 (astrofarer 3cf5a7e, 2026-11-24)"
        );
    }

    #[test]
    fn version_without_git_or_override_names_only_astrofarer() {
        assert_eq!(version_string("1.11.0", None, None), "1.11.0 (astrofarer)");
    }

    #[test]
    fn version_of_this_build_starts_with_the_package_version() {
        assert!(version().starts_with(&format!("{} (", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    fn about_has_no_private_address() {
        let text = format!("{:?}", about(App::APP_ID));
        assert!(!text.contains("gmail"), "{text}");
        assert!(!text.contains("jeremy@"), "{text}");
    }

    /// Renders the About page headlessly and checks what a user would read on it. When
    /// `KTASK_ARTIFACT_DIR` is set, the render is also saved there as `about-page.png`; use
    /// `ICED_TEST_BACKEND=tiny-skia` to draw it on the CPU.
    #[test]
    fn rendered_about_page_identifies_the_build() {
        let about = about(App::APP_ID);
        let version = version();
        let view: cosmic::Element<'_, Message> =
            cosmic::widget::about(&about, |url| Message::LaunchUrl(url.to_string()));
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(480.0, 1100.0),
            view,
        );

        let expected = [
            "Astrofarer",
            version.as_str(),
            "Illya Yalovyy (Astrofarer)",
            "System76 (COSMIC Files)",
            "Repository",
            "Support",
            "Upstream project",
            "Illya Yalovyy",
            "GPL-3.0-only",
        ];
        for text in expected {
            ui.find(text)
                .unwrap_or_else(|err| panic!("About page should show {text:?}: {err:?}"));
        }
        for text in [fl!("about-comment"), COPYRIGHT.to_string()] {
            ui.find(text.as_str())
                .unwrap_or_else(|err| panic!("About page should show {text:?}: {err:?}"));
        }

        if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            let path = PathBuf::from(dir).join("about-page.png");
            let _ = fs::remove_file(&path);
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the About page")
                .matches_image(path)
                .expect("write the About page render");
        }

        // Following the upstream link asks the application to open that URL
        ui.click("Upstream project")
            .expect("upstream link should be found");
        let messages: Vec<Message> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|m| matches!(m, Message::LaunchUrl(url) if url == UPSTREAM_URL)),
            "{messages:?}"
        );
    }
}
