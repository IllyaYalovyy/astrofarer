use std::collections::HashMap;
use std::hash::Hasher as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

use cosmic::iced::advanced::subscription::{Hasher as SubscriptionHasher, into_recipes};
use cosmic::iced::futures::channel::oneshot;
use cosmic::iced::futures::future::Either;
use cosmic::iced::futures::{self, StreamExt};
use cosmic::iced::mouse::ScrollDelta;
use cosmic::iced::runtime::keyboard::Modifiers;
use cosmic::widget;
use log::{debug, trace};
use mime_guess::mime;
use tempfile::TempDir;
use test_log::test;
use tokio::sync::Semaphore;

use std::time::{Duration, Instant};

use super::{
    Action, ColumnConfig, Command, DirProgress, DirSize, HeadingOptions, ItemMetadata,
    ItemThumbnail, Location, Message, SearchLocation, Tab, respond_to_scroll_direction,
};
use crate::app::test_utils::{
    NAME_LEN, NUM_DIRS, NUM_FILES, NUM_HIDDEN, NUM_NESTED, assert_eq_tab_path, empty_fs,
    eq_path_item, filter_dirs, read_dir_sorted, simple_fs, tab_click_new,
};
use crate::config::{IconSizes, TabConfig, ThumbCfg};
use crate::folder_size::{FolderSize, MAX_JOBS, SizeCell};
use crate::git_status::GitBadge;
use crate::scan::scan_path;
use crate::templates::Templates;

impl Tab {
    /// Asks the drive where the tab is going, if it is, and goes there.
    pub(crate) fn arrive(&mut self) -> Vec<Command> {
        let Some(visit) = self.visiting.clone() else {
            return Vec::new();
        };
        self.update(Message::Arrived(visit.look_up()), Modifiers::empty())
    }
}

mod path_bar;
mod search;

// Boilerplate for tab tests. Checks if simulated clicks selected items.
fn tab_selects_item(
    clicks: &[usize],
    modifiers: Modifiers,
    expected_selected: &[bool],
) -> io::Result<()> {
    let (_fs, mut tab) = tab_click_new(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;

    // Simulate clicks by triggering Message::Click
    for &click in clicks {
        debug!("Emitting Message::Click(Some({click})) with modifiers: {modifiers:?}");
        tab.update(Message::Click(Some(click)), modifiers);
    }

    let items = tab
        .items_opt
        .as_deref()
        .expect("tab should be populated with items");

    for (i, (&expected, actual)) in expected_selected.iter().zip(items).enumerate() {
        assert_eq!(
            expected,
            actual.state.selected,
            "expected index {i} to be {}",
            if expected {
                "selected but it was deselected"
            } else {
                "deselected but it was selected"
            }
        );
    }

    Ok(())
}

fn tab_history() -> io::Result<(TempDir, Tab, Vec<PathBuf>)> {
    let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();
    let mut tab = Tab::new(
        Location::Path(path.into()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );

    // All directories (simple_fs only produces one nested layer)
    let dirs: Vec<PathBuf> = {
        let top_level = filter_dirs(path)?;
        let mut result = Vec::new();
        for dir in top_level {
            let nested_dirs = filter_dirs(&dir)?;
            result.push(dir);
            result.extend(nested_dirs);
        }
        result
    };
    assert!(
        dirs.len() == NUM_DIRS + NUM_DIRS * NUM_NESTED,
        "Sanity check: Have {} dirs instead of {}",
        dirs.len(),
        NUM_DIRS + NUM_DIRS * NUM_NESTED
    );

    debug!("Building history by emitting Message::Location");
    for dir in &dirs {
        debug!(
            "Emitting Message::Location(Location::Path(\"{}\"))",
            dir.display()
        );
        tab.update(
            Message::Location(Location::Path(dir.clone())),
            Modifiers::empty(),
        );
        tab.arrive();
    }
    trace!("Tab history: {:?}", tab.history);

    Ok((fs, tab, dirs))
}

#[test]
fn scan_path_succeeds_on_valid_path() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, NUM_HIDDEN, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    // Read directory entries and sort as astrofarer does
    let entries = read_dir_sorted(path)?;

    debug!("Calling scan_path(\"{}\")", path.display());
    let actual = scan_path(&path.to_owned(), IconSizes::default());

    // scan_path shouldn't skip any entries
    assert_eq!(entries.len(), actual.len());

    // Correct files should be scanned
    assert!(
        entries
            .into_iter()
            .zip(actual.into_iter())
            .all(|(path, item)| eq_path_item(&path, &item))
    );

    Ok(())
}

#[test]
fn scan_path_returns_empty_vec_for_invalid_path() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    // A nonexisting path within the temp dir
    let invalid_path = path.join("ferris");
    assert!(!invalid_path.exists());

    debug!("Calling scan_path(\"{}\")", invalid_path.display());
    let actual = scan_path(&invalid_path, IconSizes::default());

    assert!(actual.is_empty());

    Ok(())
}

#[test]
fn scan_path_empty_dir_returns_empty_vec() -> io::Result<()> {
    let fs = empty_fs()?;
    let path = fs.path();

    debug!("Calling scan_path(\"{}\")", path.display());
    let actual = scan_path(&path.to_owned(), IconSizes::default());

    assert_eq!(0, path.read_dir()?.count());
    assert!(actual.is_empty());

    Ok(())
}

#[test]
fn tab_location_changes_location() -> io::Result<()> {
    let fs = simple_fs(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    // Next directory in temp directory
    // This does not have to be sorted
    let next_dir = filter_dirs(path)?
        .next()
        .expect("temp directory should have at least one directory");

    let mut tab = Tab::new(
        Location::Path(path.to_owned()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    debug!(
        "Emitting Message::Location(Location::Path(\"{}\"))",
        next_dir.display()
    );
    tab.update(
        Message::Location(Location::Path(next_dir.clone())),
        Modifiers::empty(),
    );
    tab.arrive();

    // Validate that the tab's path updated
    // NOTE: `items_opt` is set to None with Message::Location so this ONLY checks for equal paths
    // If item contents are NOT None then this needs to be reevaluated for correctness
    assert_eq_tab_path(&tab, &next_dir);
    assert!(
        tab.items_opt.is_none(),
        "Tab's `items` is not None which means this test needs to be updated"
    );

    Ok(())
}

#[test]
fn tab_click_single_selects_item() -> io::Result<()> {
    // Select the second directory with no keys held down
    tab_selects_item(&[1], Modifiers::empty(), &[false, true])
}

#[test]
fn tab_click_double_opens_folder() -> io::Result<()> {
    let (fs, mut tab) = tab_click_new(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let path = fs.path();

    // Simulate double clicking second directory
    debug!("Emitting double click Message::DoubleClick(Some(1))");
    tab.update(Message::DoubleClick(Some(1)), Modifiers::empty());
    tab.arrive();

    // Path to second directory
    let second_dir = read_dir_sorted(path)?
        .into_iter()
        .filter(|p| p.is_dir())
        .nth(1)
        .expect("should be at least two directories");

    // Location should have changed to second_dir
    assert_eq_tab_path(&tab, &second_dir);

    Ok(())
}

#[test]
fn tab_click_ctrl_selects_multiple() -> io::Result<()> {
    // Select the first and second directory by holding down ctrl
    tab_selects_item(&[0, 1], Modifiers::CTRL, &[true, true])
}

#[test]
fn tab_gonext_moves_forward_in_history() -> io::Result<()> {
    let (fs, mut tab, dirs) = tab_history()?;
    let path = fs.path();

    // Rewind to the start
    for _ in 0..dirs.len() {
        debug!("Emitting Message::GoPrevious to rewind to the start",);
        tab.update(Message::GoPrevious, Modifiers::empty());
    }
    tab.arrive();
    assert_eq_tab_path(&tab, path);

    // Back to the future. Directories should be in the order they were opened.
    for dir in dirs {
        debug!("Emitting Message::GoNext",);
        tab.update(Message::GoNext, Modifiers::empty());
        tab.arrive();
        assert_eq_tab_path(&tab, &dir);
    }

    Ok(())
}

#[test]
fn tab_goprev_moves_backward_in_history() -> io::Result<()> {
    let (fs, mut tab, dirs) = tab_history()?;
    let path = fs.path();

    for dir in dirs.into_iter().rev() {
        assert_eq_tab_path(&tab, &dir);
        debug!("Emitting Message::GoPrevious",);
        tab.update(Message::GoPrevious, Modifiers::empty());
        tab.arrive();
    }
    assert_eq_tab_path(&tab, path);

    Ok(())
}

#[test]
fn tab_scroll_up_with_ctrl_modifier_zooms() -> io::Result<()> {
    let message_maybe =
        respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: 1.0 }, &Modifiers::CTRL);
    assert!(message_maybe.is_some());
    assert!(matches!(message_maybe.unwrap(), Message::ZoomIn));
    Ok(())
}

#[test]
fn tab_scroll_up_without_ctrl_modifier_does_not_zoom() -> io::Result<()> {
    let message_maybe =
        respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: 1.0 }, &Modifiers::empty());
    assert!(message_maybe.is_none());
    Ok(())
}

#[test]
fn tab_scroll_down_with_ctrl_modifier_zooms() -> io::Result<()> {
    let message_maybe =
        respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: -1.0 }, &Modifiers::CTRL);
    assert!(message_maybe.is_some());
    assert!(matches!(message_maybe.unwrap(), Message::ZoomOut));
    Ok(())
}

#[test]
fn tab_scroll_down_without_ctrl_modifier_does_not_zoom() -> io::Result<()> {
    let message_maybe =
        respond_to_scroll_direction(ScrollDelta::Pixels { x: 0.0, y: -1.0 }, &Modifiers::empty());
    assert!(message_maybe.is_none());
    Ok(())
}
#[test]
fn tab_empty_history_does_nothing_on_prev_next() -> io::Result<()> {
    let fs = simple_fs(0, NUM_NESTED, NUM_DIRS, 0, NAME_LEN)?;
    let path = fs.path();
    let mut tab = Tab::new(
        Location::Path(path.into()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );

    // Tab's location shouldn't change if GoPrev or GoNext is triggered
    debug!("Emitting Message::GoPrevious",);
    tab.update(Message::GoPrevious, Modifiers::empty());
    tab.arrive();
    assert_eq_tab_path(&tab, path);

    debug!("Emitting Message::GoNext",);
    tab.update(Message::GoNext, Modifiers::empty());
    tab.arrive();
    assert_eq_tab_path(&tab, path);

    Ok(())
}

#[test]
fn tab_locationup_moves_up_hierarchy() -> io::Result<()> {
    let fs = simple_fs(0, NUM_NESTED, NUM_DIRS, 0, NAME_LEN)?;
    let path = fs.path();
    let mut next_dir = filter_dirs(path)?
        .next()
        .expect("should be at least one directory");

    let mut tab = Tab::new(
        Location::Path(next_dir.clone()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    // This will eventually yield false once root is hit
    while next_dir.pop() {
        debug!("Emitting Message::LocationUp",);
        tab.update(Message::LocationUp, Modifiers::empty());
        tab.arrive();
        assert_eq_tab_path(&tab, &next_dir);
    }

    Ok(())
}

#[test]
fn presses_before_the_drive_answers_each_lead_one_folder_away() -> io::Result<()> {
    use Message::{GoNext, GoPrevious, LocationUp};
    let dir = TempDir::new()?;
    let a = dir.path().canonicalize()?.join("a");
    let [b, c, d] = ["b", "b/c", "b/c/d"].map(|below| a.join(below));
    fs::create_dir_all(&d)?;
    let mut tab = Tab::new(
        Location::Path(d.clone()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.change_location(&Location::Path(d.clone()), None);
    let mut press = |presses: &[Message], expected: &Path, left: Option<&Path>| {
        let shown = tab.location.clone();
        for press in presses {
            tab.update(press.clone(), Modifiers::empty());
            assert_eq!(tab.location, shown, "waited for the drive");
        }
        let commands = tab.arrive();
        assert_eq_tab_path(&tab, expected);
        // The folder that the last press left is selected, as if each had been answered
        let selected = commands.iter().find_map(|command| match command {
            Command::ChangeLocation(_, _, selected) => selected.as_ref()?.first(),
            _ => None,
        });
        assert_eq!(selected.map(PathBuf::as_path), left, "{presses:?}");
    };
    press(&[LocationUp, LocationUp, LocationUp], &a, Some(&b));
    press(&[GoPrevious, GoPrevious], &c, Some(&b));
    press(
        &[GoNext, GoNext, GoPrevious, GoPrevious, GoPrevious],
        &d,
        Some(&c),
    );
    press(&[GoNext, GoNext, LocationUp], &a, Some(&b));

    // A chosen folder that does not answer is left again by one press
    let chosen = Message::Location(Location::Path(d.clone()));
    press(&[chosen, GoPrevious], &a, None);
    press(&[GoNext], &d, Some(&a));
    press(&[GoPrevious, GoPrevious], &b, Some(&a));
    Ok(())
}

#[test]
fn mode_calculations() {
    use super::{
        MODE_SHIFT_GROUP, MODE_SHIFT_OTHER, MODE_SHIFT_USER, get_mode_part, set_mode_part,
    };
    for user in 0..=7 {
        for group in 0..=7 {
            for other in 0..=7 {
                let mode = (user << MODE_SHIFT_USER)
                    | (group << MODE_SHIFT_GROUP)
                    | (other << MODE_SHIFT_OTHER);
                assert_eq!(format!("{mode:03o}"), format!("{user:o}{group:o}{other:o}"),);
                assert_eq!(get_mode_part(mode, MODE_SHIFT_USER), user);
                assert_eq!(get_mode_part(mode, MODE_SHIFT_GROUP), group);
                assert_eq!(get_mode_part(mode, MODE_SHIFT_OTHER), other);

                let mode_no_user = (group << MODE_SHIFT_GROUP) | (other << MODE_SHIFT_OTHER);
                assert_eq!(
                    format!("{mode_no_user:03o}"),
                    format!("0{group:o}{other:o}")
                );
                assert_eq!(set_mode_part(mode_no_user, MODE_SHIFT_USER, user), mode);

                let mode_no_group = (user << MODE_SHIFT_USER) | (other << MODE_SHIFT_OTHER);
                assert_eq!(
                    format!("{mode_no_group:03o}"),
                    format!("{user:o}0{other:o}")
                );
                assert_eq!(set_mode_part(mode_no_group, MODE_SHIFT_GROUP, group), mode);

                let mode_no_other = (user << MODE_SHIFT_USER) | (group << MODE_SHIFT_GROUP);
                assert_eq!(
                    format!("{mode_no_other:03o}"),
                    format!("{user:o}{group:o}0")
                );
                assert_eq!(set_mode_part(mode_no_other, MODE_SHIFT_OTHER, other), mode);
            }
        }
    }
}

#[test]
fn item_thumbnail_text_preview_small_utf8_returns_text() -> io::Result<()> {
    let dir = TempDir::new()?;
    let path = dir.path().join("preview.txt");
    fs::write(&path, "Hello, world!")?;
    let metadata = fs::metadata(&path)?;
    let item_metadata = ItemMetadata::Path {
        metadata,
        children_opt: None,
    };
    let thumb = ItemThumbnail::new(
        &path,
        item_metadata,
        mime::TEXT_PLAIN,
        128,
        100 * 1024 * 1024,
        1,
        8,
    )
    .unwrap();
    assert!(
        matches!(thumb, ItemThumbnail::Text(_)),
        "small text file should produce Text thumbnail"
    );
    Ok(())
}

#[test]
fn item_thumbnail_text_preview_empty_file_returns_not_image() -> io::Result<()> {
    let dir = TempDir::new()?;
    let path = dir.path().join("empty.txt");
    fs::File::create(&path)?;
    let metadata = fs::metadata(&path)?;
    let item_metadata = ItemMetadata::Path {
        metadata,
        children_opt: None,
    };
    let thumb = ItemThumbnail::new(
        &path,
        item_metadata,
        mime::TEXT_PLAIN,
        128,
        100 * 1024 * 1024,
        1,
        8,
    )
    .unwrap();
    assert!(
        matches!(thumb, ItemThumbnail::NotImage),
        "empty text file should produce NotImage (no read)"
    );
    Ok(())
}

#[test]
fn item_thumbnail_text_preview_invalid_utf8_uses_valid_prefix() -> io::Result<()> {
    let dir = TempDir::new()?;
    let path = dir.path().join("invalid_utf8.txt");
    // Valid UTF-8 "ab" then invalid byte sequence then "c"
    fs::write(&path, b"ab\xff\xfe\xfdc")?;
    let metadata = fs::metadata(&path)?;
    let item_metadata = ItemMetadata::Path {
        metadata,
        children_opt: None,
    };
    let thumb = ItemThumbnail::new(
        &path,
        item_metadata,
        mime::TEXT_PLAIN,
        128,
        100 * 1024 * 1024,
        1,
        8,
    )
    .unwrap();
    match &thumb {
        ItemThumbnail::Text(content) => {
            // Text editor content may add a trailing newline
            assert_eq!(content.text().trim_end(), "ab");
        }
        _ => panic!(
            "expected Text thumbnail with valid prefix only, got {:?}",
            thumb
        ),
    }
    Ok(())
}

// Headless UI spike: render the tab view with iced_test's Simulator, find an item by its
// text, click it, and check that the produced message selects that item.
#[test]
fn simulator_click_on_item_text_emits_click_message() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for name in ["alpha.txt", "bravo.txt", "charlie.txt"] {
        fs::write(dir.path().join(name), name)?;
    }

    let location = Location::Path(dir.path().to_owned());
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
    let expected_i = tab
        .items_opt()
        .expect("tab should be populated with items")
        .iter()
        .position(|item| item.name == "bravo.txt")
        .expect("bravo.txt should be listed");

    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::new(tab.view(
        &key_binds,
        &modifiers,
        false,
        &[],
        &crate::templates::NO_TEMPLATES,
    ));
    // The view inserts a zero-width space after dots so long names can wrap.
    ui.click("bravo.\u{200b}txt")
        .expect("item text should be found");

    let messages: Vec<Message> = ui.into_messages().collect();
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, Message::Click(Some(i)) if *i == expected_i)),
        "expected Message::Click(Some({expected_i})), got {messages:?}"
    );
    Ok(())
}

const COLUMNS_FRAME: cosmic::iced::Size = cosmic::iced::Size::new(900.0, 420.0);

/// A tab over a few small files with fixed modification times, for list view layout tests.
fn columns_tab(config: TabConfig) -> io::Result<(TempDir, Tab)> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("projects"))?;
    for (name, contents, mtime) in [
        ("alpha.txt", "alpha", 1_600_000_000),
        ("holiday-photo.png", "not really a picture", 1_650_000_000),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, contents)?;
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(mtime, 0))?;
    }
    let location = Location::Path(dir.path().to_owned());
    let (parent_item_opt, items) = location.scan(IconSizes::default());
    let mut tab = Tab::new(
        location,
        config,
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.parent_item_opt = parent_item_opt;
    tab.set_items(items);
    Ok((dir, tab))
}

fn text_bounds<M>(
    ui: &mut iced_test::Simulator<'_, M, cosmic::Theme, cosmic::Renderer>,
    text: &str,
) -> cosmic::iced::Rectangle {
    ui.find(text)
        .unwrap_or_else(|err| panic!("{text:?} should be shown: {err:?}"))
        .bounds()
}

/// Saves the render to `KTASK_ARTIFACT_DIR` when it is set; use `ICED_TEST_BACKEND=tiny-skia`.
fn save_render<M>(
    ui: &mut iced_test::Simulator<'_, M, cosmic::Theme, cosmic::Renderer>,
    name: &str,
) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let path = PathBuf::from(dir).join(format!("{name}.png"));
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the list view")
            .matches_image(path)
            .expect("write the list view render");
    }
}

#[test]
fn git_badges_sit_on_the_icons_of_both_views() -> io::Result<()> {
    use super::View;
    use iced_test::selector::Candidate;

    let dir = tempfile::tempdir()?;
    for name in ["clean.txt", "edited.txt", "new.txt"] {
        fs::write(dir.path().join(name), name)?;
    }
    image::RgbImage::from_pixel(320, 200, image::Rgb([230, 200, 40]))
        .save(dir.path().join("photo.png"))
        .expect("image");
    let mut tab = Tab::new(
        Location::Path(dir.path().to_owned()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    let photo = dir.path().join("photo.png");
    let thumbnail = widget::image::Handle::from_path(&photo);
    tab.update(
        Message::Thumbnail(photo, ItemThumbnail::Image(thumbnail, None)),
        Modifiers::empty(),
    );
    let badges = [
        ("edited.txt", GitBadge::Modified),
        ("new.txt", GitBadge::Untracked),
        ("photo.png", GitBadge::Modified),
    ]
    .map(|(name, badge)| (dir.path().join(name), badge));
    tab.set_git_badges(
        &[dir.path().to_owned()],
        &Arc::new(badges.into_iter().collect()),
    );

    // The condensed list is another layout
    for (view, width, name) in [
        (View::Grid, 700.0, "grid"),
        (View::List, 900.0, "list"),
        (View::List, 400.0, "condensed-list"),
    ] {
        tab.set_view(view);
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(width, 400.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        save_render(&mut ui, &format!("git-badges-{name}"));
        for (file, badge) in [
            ("clean.txt", None),
            ("edited.txt", Some("M")),
            ("new.txt", Some("?")),
            ("photo.png", Some("M")),
        ] {
            let label = text_bounds(&mut ui, &crate::item::Item::display_name(file));
            // The icon is above the name in the grid and left of it in the list
            let on_icon = |bounds: cosmic::iced::Rectangle| {
                let (x, y) = (
                    bounds.center_x() - label.center_x(),
                    bounds.center_y() - label.center_y(),
                );
                if view == View::Grid {
                    x.abs() < 40.0 && (-80.0..0.0).contains(&y)
                } else {
                    bounds.x < label.x && y.abs() < 32.0
                }
            };
            for letter in ["M", "?"] {
                let found = ui.find(|candidate: Candidate<'_>| match candidate {
                    Candidate::Text {
                        content, bounds, ..
                    } if content == letter && on_icon(bounds) => Some(()),
                    _ => None,
                });
                assert_eq!(
                    found.is_ok(),
                    badge == Some(letter),
                    "{name} {file} {letter}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn symbolic_links_are_marked_in_every_view_and_open_their_targets() -> io::Result<()> {
    use super::{Command, View};
    use cosmic::iced::Rectangle;
    use iced_test::selector::Candidate;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let path = |name: &str| dir.path().join(name);
    fs::write(path("file.txt"), "text")?;
    fs::create_dir(path("folder"))?;
    image::RgbImage::from_pixel(64, 64, image::Rgb([230, 200, 40]))
        .save(path("photo.png"))
        .expect("image");
    fs::hard_link(path("file.txt"), path("hard.txt"))?;
    symlink("file.txt", path("to-file.txt"))?;
    symlink("folder", path("to-folder"))?;
    symlink("photo.png", path("to-photo.png"))?;
    symlink("missing.txt", path("to-nothing.txt"))?;
    let links = ["to-file.txt", "to-folder", "to-photo.png", "to-nothing.txt"];
    let others = ["file.txt", "folder", "hard.txt", "photo.png"];

    let mut tab = Tab::new(
        Location::Path(dir.path().to_owned()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    for name in ["photo.png", "to-photo.png"] {
        let thumbnail = widget::image::Handle::from_path(path("photo.png"));
        tab.update(
            Message::Thumbnail(path(name), ItemThumbnail::Image(thumbnail, None)),
            Modifiers::empty(),
        );
    }
    // A link can have a Git badge too
    tab.set_git_badges(
        &[dir.path().to_owned()],
        &Arc::new(
            [(path("to-file.txt"), GitBadge::Untracked)]
                .into_iter()
                .collect(),
        ),
    );

    let smallest = IconSizes {
        list: 50.try_into().unwrap(),
        grid: 50.try_into().unwrap(),
    };
    for (view, width, name, icon_sizes, selected) in [
        (View::Grid, 700.0, "grid", IconSizes::default(), false),
        (View::List, 900.0, "list", IconSizes::default(), false),
        // The condensed list is another layout
        (View::List, 400.0, "condensed", IconSizes::default(), false),
        (
            View::Grid,
            700.0,
            "grid-selected",
            IconSizes::default(),
            true,
        ),
        (
            View::List,
            900.0,
            "list-selected",
            IconSizes::default(),
            true,
        ),
        (View::Grid, 700.0, "grid-small", smallest, false),
        (View::List, 900.0, "list-small", smallest, false),
        (View::List, 400.0, "condensed-small", smallest, false),
    ] {
        tab.set_view(view);
        tab.config.icon_sizes = icon_sizes;
        for item in tab.items_opt.iter_mut().flatten() {
            item.state.selected = selected;
        }
        let size = crate::icon_badge::badge_size(match (view, width < 600.0) {
            (View::Grid, _) => icon_sizes.grid(),
            (View::List, false) => icon_sizes.list(),
            (View::List, true) => icon_sizes.list_condensed(),
        });
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(width, 600.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        save_render(&mut ui, &format!("symbolic-links-{name}"));
        for file in links.into_iter().chain(others) {
            let label = text_bounds(&mut ui, &crate::item::Item::display_name(file));
            // Badges are the only square containers of their size. The icon is above
            // the name in the grid and left of it in the list.
            let mut badges: Vec<Rectangle> = Vec::new();
            let _ = ui.find(|candidate: Candidate<'_>| {
                if let Candidate::Container { bounds, .. } = candidate
                    && bounds.width == size
                    && bounds.height == size
                    && if view == View::Grid {
                        (bounds.center_x() - label.center_x()).abs() < 40.0
                            && (-80.0..0.0).contains(&(bounds.center_y() - label.center_y()))
                    } else {
                        bounds.x < label.x && (bounds.center_y() - label.center_y()).abs() < 24.0
                    }
                    && !badges.contains(&bounds)
                {
                    badges.push(bounds);
                }
                None::<()>
            });
            let expected = usize::from(links.contains(&file)) + usize::from(file == "to-file.txt");
            assert_eq!(badges.len(), expected, "{name} {file}");
            if let [one, other] = badges[..] {
                assert!(
                    one.intersection(&other).is_none(),
                    "{name} {one:?} {other:?}"
                );
            }
        }
    }

    // Opening a link goes to the folder or opens the file it leads to
    let index = |tab: &Tab, name: &str| {
        let items = tab.items_opt.as_ref().expect("items");
        items.iter().position(|item| item.name == name)
    };
    let commands = tab.update(
        Message::DoubleClick(index(&tab, "to-file.txt")),
        Modifiers::empty(),
    );
    assert!(
        commands.iter().any(|command| matches!(
            command,
            Command::OpenFile(paths) if paths[..] == [path("to-file.txt")]
        )),
        "{commands:?}"
    );
    tab.update(
        Message::DoubleClick(index(&tab, "to-folder")),
        Modifiers::empty(),
    );
    tab.arrive();
    assert_eq!(
        tab.location.path_opt().map(fs::canonicalize).transpose()?,
        Some(fs::canonicalize(path("folder"))?)
    );
    Ok(())
}

// The expected numbers are those of the fixed 200 px Modified and 100 px Size columns that
// list view had before columns could be configured; a user without settings keeps them.
#[test]
fn default_list_columns_keep_their_layout() -> io::Result<()> {
    let (_dir, tab) = columns_tab(TabConfig::default())?;
    let cosmic::cosmic_theme::Spacing {
        space_s, space_xxs, ..
    } = cosmic::theme::spacing();
    let (inset, gap) = (f32::from(space_s + space_xxs), f32::from(space_xxs));
    let right = COLUMNS_FRAME.width - inset;
    let alpha_modified = tab
        .format_time(std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000))
        .to_string();

    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );

    assert_eq!(text_bounds(&mut ui, "Name").x, inset);
    assert_eq!(text_bounds(&mut ui, "Modified").x, right - 300.0);
    assert_eq!(text_bounds(&mut ui, "Size").x, right - 100.0);

    let modified = text_bounds(&mut ui, &alpha_modified);
    assert_eq!((modified.x, modified.width), (right - 300.0 - gap, 200.0));
    let size = text_bounds(&mut ui, &crate::format_size(5));
    assert_eq!((size.x, size.width), (right - 100.0, 100.0));

    assert!(ui.find("Type").is_err(), "Type is hidden by default");
    assert!(ui.find("Created").is_err(), "Created is hidden by default");
    save_render(&mut ui, "default-columns");
    Ok(())
}

fn sorted_names(tab: &Tab) -> Vec<String> {
    tab.column_sort()
        .expect("tab should be populated with items")
        .iter()
        .map(|(_, item)| item.name.clone())
        .collect()
}

fn config_showing(columns: &[HeadingOptions]) -> TabConfig {
    let mut config = TabConfig::default();
    for &column in columns {
        config.columns.toggle(column);
    }
    config
}

fn all_columns() -> TabConfig {
    config_showing(&[HeadingOptions::Created, HeadingOptions::Type])
}

#[test]
fn type_sort_orders_by_kind_then_name_and_keeps_folders_first() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("zebra-folder"))?;
    for name in ["a-second", "b-first", "c-second"] {
        fs::write(dir.path().join(name), name)?;
    }
    let location = Location::Path(dir.path().to_owned());
    let (_, mut items) = location.scan(IconSizes::default());
    // Types without a description are labelled with the type itself, on any system
    for item in &mut items {
        if !item.metadata.is_dir() {
            let kind = item.name.split_once('-').map_or("", |(_, kind)| kind);
            item.mime = format!("application/x-astrofarer-{kind}").parse().unwrap();
        }
    }
    let mut tab = Tab::new(
        location,
        config_showing(&[HeadingOptions::Type]),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(items);
    let folder = tab
        .items_opt()
        .unwrap()
        .iter()
        .find(|i| i.metadata.is_dir());
    assert_eq!(folder.unwrap().type_label(), crate::fl!("type-folder"));
    tab.sort_name = HeadingOptions::Type;

    // "application/x-astrofarer-first" < "...-second" < "Folder"
    for (folders_first, ascending, expected) in [
        (
            true,
            true,
            ["zebra-folder", "b-first", "a-second", "c-second"],
        ),
        (
            true,
            false,
            ["zebra-folder", "a-second", "c-second", "b-first"],
        ),
        (
            false,
            true,
            ["b-first", "a-second", "c-second", "zebra-folder"],
        ),
        (
            false,
            false,
            ["zebra-folder", "a-second", "c-second", "b-first"],
        ),
    ] {
        tab.config.folders_first = folders_first;
        tab.sort_direction = ascending;
        assert_eq!(
            sorted_names(&tab),
            expected,
            "folders first {folders_first}, ascending {ascending}"
        );
    }
    Ok(())
}

#[test]
fn created_sort_puts_unknown_times_last_and_keeps_folders_first() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    // Made in this order, far enough apart for distinct creation times
    for name in ["m-oldest", "z-middle", "a-newest", "k-folder"] {
        if name.ends_with("folder") {
            fs::create_dir(dir.path().join(name))?;
        } else {
            fs::write(dir.path().join(name), name)?;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    fs::write(dir.path().join("b-unknown"), "unknown")?;
    let location = Location::Path(dir.path().to_owned());
    let (_, mut items) = location.scan(IconSizes::default());
    for item in &mut items {
        if item.name == "b-unknown" {
            // A location that records no creation time
            item.metadata = ItemMetadata::SimpleFile { size: 7 };
            assert_eq!(item.metadata.created(), None);
        } else {
            assert!(
                item.metadata.created().is_some(),
                "filesystem records no btime"
            );
        }
    }
    let mut tab = Tab::new(
        location,
        config_showing(&[HeadingOptions::Created]),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(items);
    tab.sort_name = HeadingOptions::Created;

    for (folders_first, ascending, expected) in [
        (
            true,
            true,
            ["k-folder", "m-oldest", "z-middle", "a-newest", "b-unknown"],
        ),
        (
            true,
            false,
            ["k-folder", "a-newest", "z-middle", "m-oldest", "b-unknown"],
        ),
        (
            false,
            true,
            ["m-oldest", "z-middle", "a-newest", "k-folder", "b-unknown"],
        ),
        (
            false,
            false,
            ["k-folder", "a-newest", "z-middle", "m-oldest", "b-unknown"],
        ),
    ] {
        tab.config.folders_first = folders_first;
        tab.sort_direction = ascending;
        assert_eq!(
            sorted_names(&tab),
            expected,
            "folders first {folders_first}, ascending {ascending}"
        );
    }
    Ok(())
}

#[cfg(feature = "gvfs")]
#[test]
fn gvfs_items_show_and_sort_by_the_reported_creation_time() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    // Years apart, so the cells differ. `None` is a backend that reports no creation time.
    let entries = [
        ("a-newer", Some(1_650_000_000)),
        ("b-unknown", None),
        ("c-older", Some(1_500_000_000)),
    ];
    let mut items = Vec::new();
    for (name, created) in entries {
        let path = dir.path().join(name);
        fs::write(&path, name)?;
        let info = gio::FileInfo::new();
        info.set_name(name);
        info.set_display_name(name);
        info.set_file_type(gio::FileType::Regular);
        info.set_size(1);
        info.set_attribute_uint64(gio::FILE_ATTRIBUTE_TIME_MODIFIED, 1_700_000_000);
        if let Some(secs) = created {
            info.set_attribute_uint64(gio::FILE_ATTRIBUTE_TIME_CREATED, secs);
        }
        let item = crate::item::item_from_gvfs_info(path, info.into(), IconSizes::default());
        assert!(matches!(item.metadata, ItemMetadata::GvfsPath { .. }));
        assert_eq!(
            item.metadata.created(),
            created.map(|secs| std::time::UNIX_EPOCH + Duration::from_secs(secs)),
            "{name}"
        );
        items.push(item);
    }
    let mut tab = Tab::new(
        Location::Path(dir.path().to_owned()),
        config_showing(&[HeadingOptions::Created]),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(items);
    tab.sort_name = HeadingOptions::Created;
    for (ascending, expected) in [
        (true, ["c-older", "a-newer", "b-unknown"]),
        (false, ["a-newer", "c-older", "b-unknown"]),
    ] {
        tab.sort_direction = ascending;
        assert_eq!(sorted_names(&tab), expected, "ascending {ascending}");
    }

    let format = |secs| {
        tab.format_time(std::time::UNIX_EPOCH + Duration::from_secs(secs))
            .to_string()
    };
    let (newer, older, epoch) = (format(1_650_000_000), format(1_500_000_000), format(0));
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    // Row cells start one gap left of their header, as in the default layout
    let gap = f32::from(cosmic::theme::spacing().space_xxs);
    let column_x = text_bounds(&mut ui, "Created").x - gap;
    for (name, cell) in [("a-newer", &newer), ("c-older", &older)] {
        let (name, cell) = (text_bounds(&mut ui, name), text_bounds(&mut ui, cell));
        assert_eq!((cell.x, cell.y), (column_x, name.y));
    }
    assert!(ui.find(epoch.as_str()).is_err(), "unknown must stay blank");
    save_render(&mut ui, "gvfs-created-column");
    Ok(())
}

/// Four files with their own permissions; the one named last cannot be read by its location.
fn attributes_tab() -> io::Result<(TempDir, Tab, u32)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir()?;
    for (name, mode) in [
        ("a-script.sh", 0o750),
        ("b-archive.tar.gz", 0o600),
        ("c-README", 0o644),
        ("d-unknown.txt", 0o644),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, name)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
    }
    let uid = fs::metadata(dir.path())?.uid();
    let location = Location::Path(dir.path().to_owned());
    let (_, mut items) = location.scan(IconSizes::default());
    for item in &mut items {
        if item.name == "d-unknown.txt" {
            item.metadata = ItemMetadata::SimpleFile { size: 1 };
        }
    }
    let mut tab = Tab::new(
        location,
        config_showing(&[
            HeadingOptions::Modified,
            HeadingOptions::Owner,
            HeadingOptions::Permissions,
            HeadingOptions::Extension,
        ]),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_items(items);
    Ok((dir, tab, uid))
}

/// The text drawn under `heading` in the row of each file of [`attributes_tab`].
fn attribute_cells(tab: &Tab, heading: &str) -> [String; 4] {
    use iced_test::selector::{Candidate, Target};

    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    save_render(&mut ui, "owner-permissions-extension");
    // Cells start at most one gap left of their heading
    let gap = f32::from(cosmic::theme::spacing().space_xxs);
    let header = text_bounds(&mut ui, heading);
    [
        "a-script.sh",
        "b-archive.tar.gz",
        "c-README",
        "d-unknown.txt",
    ]
    .map(|name| {
        let row = text_bounds(&mut ui, &crate::item::Item::display_name(name));
        let cell = ui.find(|candidate: Candidate<'_>| {
            let Candidate::Text { bounds, .. } = candidate else {
                return None;
            };
            ((header.x - gap..=header.x).contains(&bounds.x)
                && (bounds.center_y() - row.center_y()).abs() < 1.0)
                .then(|| Target::from(candidate))
        });
        match cell {
            Ok(Target::Text { content, .. }) => content,
            cell => panic!("no {heading} cell for {name}: {cell:?}"),
        }
    })
}

#[test]
fn owner_permissions_and_extension_are_shown_and_sorted() -> io::Result<()> {
    let (_dir, mut tab, uid) = attributes_tab()?;
    let number = uid.to_string();

    // The list is complete before the name of the owner is known, and without waiting for it
    assert_eq!(tab.next_user_to_name(), Some(uid));
    assert_eq!(
        attribute_cells(&tab, "Owner"),
        [number.as_str(), &number, &number, ""]
    );
    assert_eq!(
        attribute_cells(&tab, "Permissions"),
        ["rwxr-x---", "rw-------", "rw-r--r--", ""]
    );
    assert_eq!(attribute_cells(&tab, "Extension"), ["sh", "gz", "", "txt"]);

    // A user without a name keeps the number and is not looked up again
    tab.update(Message::UserName(uid, None), Modifiers::empty());
    assert_eq!(tab.next_user_to_name(), None);
    assert_eq!(
        tab.owner_label(&tab.items_opt().unwrap()[0]).unwrap(),
        number
    );
    tab.update(
        Message::UserName(uid, Some("ada".into())),
        Modifiers::empty(),
    );
    assert_eq!(attribute_cells(&tab, "Owner"), ["ada", "ada", "ada", ""]);

    let (script, archive, readme, unknown) = (
        "a-script.sh",
        "b-archive.tar.gz",
        "c-README",
        "d-unknown.txt",
    );
    for (column, ascending, expected) in [
        (
            HeadingOptions::Owner,
            true,
            [script, archive, readme, unknown],
        ),
        (
            HeadingOptions::Permissions,
            true,
            [archive, readme, script, unknown],
        ),
        (
            HeadingOptions::Permissions,
            false,
            [script, readme, archive, unknown],
        ),
        (
            HeadingOptions::Extension,
            true,
            [archive, script, unknown, readme],
        ),
        (
            HeadingOptions::Extension,
            false,
            [unknown, script, archive, readme],
        ),
    ] {
        tab.sort_name = column;
        tab.sort_direction = ascending;
        assert_eq!(sorted_names(&tab), expected, "{column:?} {ascending}");
    }

    // Nothing is looked up for a column that is not shown
    tab.user_names.clear();
    tab.config.columns.toggle(HeadingOptions::Owner);
    assert_eq!(tab.next_user_to_name(), None);
    Ok(())
}

#[cfg(feature = "gvfs")]
#[test]
fn gvfs_owner_and_permissions_are_those_the_location_reports() {
    use crate::item::Owner;

    let item = |fill: &dyn Fn(&gio::FileInfo)| {
        let info = gio::FileInfo::new();
        info.set_name("file.txt");
        info.set_display_name("file.txt");
        info.set_file_type(gio::FileType::Regular);
        info.set_size(1);
        fill(&info);
        crate::item::item_from_gvfs_info("/x/file.txt".into(), info.into(), IconSizes::default())
    };
    let named = item(&|info| {
        info.set_attribute_string(gio::FILE_ATTRIBUTE_OWNER_USER, "remote-user");
        info.set_attribute_uint32(gio::FILE_ATTRIBUTE_UNIX_UID, 0);
        info.set_attribute_uint32(gio::FILE_ATTRIBUTE_UNIX_MODE, 0o100_640);
    });
    assert_eq!(named.metadata.owner(), Some(Owner::Reported("remote-user")));
    assert_eq!(named.metadata.permissions(), Some(0o640));
    // User 0 there is not looked up here
    let numbered = item(&|info| info.set_attribute_uint32(gio::FILE_ATTRIBUTE_UNIX_UID, 0));
    assert_eq!(numbered.metadata.owner(), Some(Owner::Reported("0")));
    let silent = item(&|_| ());
    assert_eq!(silent.metadata.owner(), None);
    assert_eq!(silent.metadata.permissions(), None);
}

#[test]
fn header_sort_starts_newest_first_for_times_and_ascending_otherwise() -> io::Result<()> {
    let (_dir, mut tab) = columns_tab(all_columns())?;
    for (column, ascending) in [
        (HeadingOptions::Created, false),
        (HeadingOptions::Type, true),
        (HeadingOptions::Modified, false),
    ] {
        tab.update(Message::ToggleSort(column), Modifiers::empty());
        assert_eq!(tab.sort_options().0, column);
        assert_eq!(tab.sort_options().1, ascending, "{column:?}");
        tab.update(Message::ToggleSort(column), Modifiers::empty());
        assert_eq!(tab.sort_options().1, !ascending, "{column:?}");
    }
    Ok(())
}

#[test]
fn hiding_the_sorted_column_falls_back_to_name() -> io::Result<()> {
    let (_dir, mut tab) = columns_tab(all_columns())?;
    let location = tab.location.normalize().to_string();
    tab.sort_name = HeadingOptions::Type;
    tab.sort_direction = false;

    // Hiding another column leaves the sort alone
    let mut config = tab.config;
    config.columns.toggle(HeadingOptions::Created);
    let commands = tab.update(Message::Config(config), Modifiers::empty());
    assert!(!commands.iter().any(|c| matches!(c, Command::SetSort(..))));
    assert_eq!(tab.sort_options().0, HeadingOptions::Type);

    config.columns.toggle(HeadingOptions::Type);
    let commands = tab.update(Message::Config(config), Modifiers::empty());
    assert!(
        commands.iter().any(|c| matches!(
            c,
            Command::SetSort(l, HeadingOptions::Name, true) if *l == location
        )),
        "{commands:?}"
    );
    assert_eq!(
        (tab.sort_name, tab.sort_direction),
        (HeadingOptions::Name, true)
    );

    // A sort stored for a folder by a column hidden since is not applied either
    for column in [
        HeadingOptions::Type,
        HeadingOptions::Created,
        HeadingOptions::Modified,
    ] {
        let mut tab = Tab::new(
            tab.location.clone(),
            if column == HeadingOptions::Modified {
                config_showing(&[column])
            } else {
                TabConfig::default()
            },
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.sort_name = column;
        tab.sort_direction = false;
        let (sort_name, sort_direction, _) = tab.sort_options();
        assert_eq!(
            (sort_name, sort_direction),
            (HeadingOptions::Name, true),
            "{column:?}"
        );
    }
    Ok(())
}

#[test]
fn type_to_select_ignores_the_direction_of_a_hidden_sort() -> io::Result<()> {
    let (_dir, mut tab) = columns_tab(TabConfig::default())?;
    tab.sort_name = HeadingOptions::Type;
    tab.sort_direction = false;
    fs::write(tab.location.path_opt().unwrap().join("also.txt"), "also")?;
    tab.set_items(tab.location.scan(IconSizes::default()).1);

    // Type is hidden, so the list is shown A-Z and the first match is the first one
    assert!(tab.select_by_prefix("al"));
    let selected = tab.selected_locations();
    assert_eq!(
        selected,
        [Location::Path(
            tab.location.path_opt().unwrap().join("alpha.txt")
        )]
    );
    tab.select_none();
    assert!(tab.select_by_prefix("a"));
    assert_eq!(tab.selected_locations()[0], selected[0]);
    Ok(())
}

#[test]
fn trash_and_search_keep_their_columns_and_sort() {
    use HeadingOptions::{Modified, Size as SizeColumn, TrashedOn};

    let mut config = all_columns();
    config.columns.toggle(Modified);
    config.columns.toggle(SizeColumn);
    config.columns.modified_width = 400;
    let new_tab = |location| {
        let tab = Tab::new(
            location,
            config,
            ThumbCfg::default(),
            None,
            widget::Id::unique(),
            None,
        );
        tab.size_opt.set(Some(COLUMNS_FRAME));
        tab
    };

    let mut trash = new_tab(Location::Trash);
    trash.sort_name = TrashedOn;
    trash.sort_direction = false;
    assert!(!trash.columns_customizable());
    assert_eq!(
        trash.list_columns().columns,
        [(TrashedOn, 200.0), (SizeColumn, 100.0)]
    );
    assert_eq!(
        (trash.sort_options().0, trash.sort_options().1),
        (TrashedOn, false)
    );
    trash.sort_name = SizeColumn;
    assert_eq!(trash.sort_options().0, SizeColumn);

    let search = new_tab(Location::Search(
        SearchLocation::Path(std::env::temp_dir()),
        "term".into(),
        false,
        Instant::now(),
    ));
    assert!(!search.columns_customizable());
    assert_eq!(
        search.list_columns().columns,
        [(Modified, 200.0), (SizeColumn, 100.0)]
    );
    assert_eq!(search.sort_options(), (Modified, false, false));
}

/// The tab view driven like a running application: every event is followed by the tab
/// update and a rebuilt view that keeps the widget state.
struct ColumnsUi {
    tab: Tab,
    renderer: cosmic::Renderer,
    cache: Option<cosmic::iced::runtime::user_interface::Cache>,
    commands: Vec<Command>,
    messages: Vec<Message>,
}

impl ColumnsUi {
    fn new(tab: Tab) -> Self {
        use cosmic::iced::core::renderer::Headless;
        // Named through the trait: without wgpu, `cosmic::Renderer` is the tiny-skia
        // renderer, whose own `new` would be picked instead
        let renderer =
            cosmic::iced::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(14.0),
                Some("tiny-skia"),
            ))
            .expect("headless renderer");
        Self {
            tab,
            renderer,
            cache: Some(Default::default()),
            commands: Vec::new(),
            messages: Vec::new(),
        }
    }

    fn send(&mut self, at: cosmic::iced::Point, event: cosmic::iced::mouse::Event) {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut messages = Vec::new();
        let mut ui = cosmic::iced::runtime::UserInterface::build(
            self.tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
            COLUMNS_FRAME,
            self.cache.take().unwrap(),
            &mut self.renderer,
        );
        let _ = ui.update(
            &[cosmic::iced::Event::Mouse(event)],
            cosmic::iced::mouse::Cursor::Available(at),
            &mut self.renderer,
            &mut cosmic::iced::core::clipboard::Null,
            &mut messages,
        );
        self.cache = Some(ui.into_cache());
        for message in messages {
            self.messages.push(message.clone());
            self.commands
                .extend(self.tab.update(message, Modifiers::empty()));
        }
    }

    fn press(&mut self, at: cosmic::iced::Point) {
        use cosmic::iced::mouse::{Button, Event};
        self.send(at, Event::CursorMoved { position: at });
        self.send(at, Event::ButtonPressed(Button::Left));
    }

    fn release(&mut self, at: cosmic::iced::Point) {
        use cosmic::iced::mouse::{Button, Event};
        self.send(at, Event::ButtonReleased(Button::Left));
    }

    /// Drags from `from` by `offset` in several moves.
    fn drag(&mut self, from: cosmic::iced::Point, offset: f32) {
        use cosmic::iced::mouse::Event;
        self.press(from);
        let mut at = from;
        for step in 1..=4u8 {
            at.x = from.x + offset * f32::from(step) / 4.0;
            self.send(at, Event::CursorMoved { position: at });
        }
        self.release(at);
    }

    /// Position of the divider left of the named heading.
    fn divider(&self, heading: &str) -> cosmic::iced::Point {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            COLUMNS_FRAME,
            self.tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        let bounds = text_bounds(&mut ui, heading);
        cosmic::iced::Point::new(bounds.x, bounds.center_y())
    }

    fn saved_columns(&self) -> Vec<ColumnConfig> {
        self.commands
            .iter()
            .filter_map(|command| match command {
                Command::SetColumns(columns) => Some(*columns),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn dragging_a_divider_resizes_and_double_clicking_it_resets() -> io::Result<()> {
    let (_dir, tab) = columns_tab(TabConfig::default())?;
    let mut ui = ColumnsUi::new(tab);

    // Widening Name by moving its divider right takes the room from Modified
    let divider = ui.divider("Modified");
    ui.drag(divider, 60.0);
    assert_eq!(ui.tab.config.columns.modified_width, 140);
    assert_eq!(ui.tab.config.columns.size_width, 100);
    assert_eq!(ui.divider("Modified").x, divider.x + 60.0);
    // Saved once, when the divider is released
    assert_eq!(ui.saved_columns(), [ui.tab.config.columns]);

    // Narrowing stops at the minimum width
    let divider = ui.divider("Size");
    ui.drag(divider, 500.0);
    assert_eq!(
        ui.tab.config.columns.size_width,
        crate::columns::MIN_COLUMN_WIDTH as u16
    );
    assert_eq!(ui.saved_columns().len(), 2);

    // Double-clicking a divider restores that column only
    let divider = ui.divider("Modified");
    ui.press(divider);
    ui.release(divider);
    ui.press(divider);
    ui.release(divider);
    assert_eq!(ui.tab.config.columns.modified_width, 200);
    assert_eq!(
        ui.tab.config.columns.size_width,
        crate::columns::MIN_COLUMN_WIDTH as u16
    );
    assert_eq!(ui.saved_columns().last(), Some(&ui.tab.config.columns));
    assert_eq!(ui.saved_columns().len(), 3);

    // None of this sorted the list
    assert!(
        !ui.messages
            .iter()
            .any(|m| matches!(m, Message::ToggleSort(_))),
        "{:?}",
        ui.messages
    );

    // A click on a heading away from the divider still does
    let mut heading = ui.divider("Modified");
    heading.x += 20.0;
    ui.press(heading);
    ui.release(heading);
    assert_eq!(ui.tab.sort_name, HeadingOptions::Modified);
    Ok(())
}

// libcosmic's menu overlay cannot be searched for text, so its entries are clicked by
// position: 36 px rows starting where the header was right-clicked.
#[test]
fn header_context_menu_offers_the_optional_columns() -> io::Result<()> {
    use cosmic::iced::mouse::{Button, Event as MouseEvent};

    let (_dir, tab) = columns_tab(TabConfig::default())?;
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    for (row, column) in (0u8..).zip(crate::columns::OPTIONAL_COLUMNS) {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            COLUMNS_FRAME,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        let header = text_bounds(&mut ui, "Name").center();
        ui.point_at(header);
        let _ = ui.simulate([
            cosmic::iced::Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
            cosmic::iced::Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
        ]);
        if row == 0 {
            save_render(&mut ui, "header-context-menu");
        }
        let entry =
            cosmic::iced::Point::new(header.x + 40.0, header.y + 18.0 + 36.0 * f32::from(row));
        // As with a real pointer, the menu is set up where it was opened and then
        // followed to the entry
        let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
        let _ = ui.simulate([moved(header)]);
        ui.point_at(entry);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());
        let toggled: Vec<_> = ui
            .into_messages()
            .filter_map(|message| match message {
                Message::ContextAction(Action::ToggleColumn(column)) => Some(column),
                _ => None,
            })
            .collect();
        assert_eq!(toggled, [column], "menu row {row}");
    }
    Ok(())
}

// The menu is clicked by position as above; the saved renders show the entries.
#[test]
fn context_menu_offers_to_calculate_folder_sizes() -> io::Result<()> {
    use cosmic::iced::mouse::{Button, Event as MouseEvent};

    let (_dir, mut tab) = columns_tab(TabConfig::default())?;
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let size = cosmic::iced::Size::new(900.0, 900.0);
    let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
    // Where each entry is drawn, from a right-click on the empty area or the folder
    for (selected, busy, entry_y, render) in [
        (false, false, 653.0, "context-menu-calculate-all"),
        (true, false, 579.0, "context-menu-calculate-selected"),
        (false, true, 685.0, "context-menu-stop"),
        (true, true, 611.0, "context-menu-stop-selected"),
    ] {
        if busy {
            tab.update(Message::CalculateAllFolderSizes, Modifiers::empty());
        }
        tab.select_none();
        if selected {
            tab.select_name("projects");
        }
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            size,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        let open = if selected {
            text_bounds(&mut ui, "projects").center()
        } else {
            cosmic::iced::Point::new(300.0, 300.0)
        };
        ui.point_at(open);
        let _ = ui.simulate([
            cosmic::iced::Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
            cosmic::iced::Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
        ]);
        let _ = ui.simulate([moved(open)]);
        save_render(&mut ui, render);
        let entry = cosmic::iced::Point::new(open.x + 40.0, entry_y);
        ui.point_at(entry);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());
        let chosen: Vec<_> = ui
            .into_messages()
            .filter_map(|message| match message {
                Message::ContextAction(action) => Some(action),
                _ => None,
            })
            .collect();
        let expected = if busy {
            Action::StopFolderSizes
        } else if selected {
            Action::CalculateSelectedFolderSizes
        } else {
            Action::CalculateAllFolderSizes
        };
        assert_eq!(chosen, [expected], "{render}");
    }
    Ok(())
}

// Clicked by position as above; the saved render shows the submenu.
#[test]
fn context_menu_offers_the_templates() -> io::Result<()> {
    use cosmic::iced::Point;
    use cosmic::iced::mouse::{Button, Event as MouseEvent};

    let (_dir, tab) = columns_tab(TabConfig::default())?;
    let templates_dir = tempfile::tempdir()?;
    let names = ["Letter.odt", "Notes.txt"];
    for name in names {
        fs::write(templates_dir.path().join(name), name)?;
    }
    let templates = Templates::from_dir(templates_dir.path());
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
    for (row, name) in (0u8..).zip(names) {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(900.0, 900.0),
            tab.view(&key_binds, &modifiers, false, &[], &templates),
        );
        let open = Point::new(200.0, 300.0);
        ui.point_at(open);
        let _ = ui.simulate([
            cosmic::iced::Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
            cosmic::iced::Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
        ]);
        let _ = ui.simulate([moved(open)]);
        // The third entry, below "New file"
        let parent = Point::new(open.x + 60.0, open.y + 91.0);
        ui.point_at(parent);
        let _ = ui.simulate([moved(parent)]);
        let _ = ui.simulate([moved(parent)]);
        if row == 0 {
            save_render(&mut ui, "context-menu-new-document");
        }
        // The submenu opens beside the 360 px wide menu
        let entry = Point::new(open.x + 420.0, parent.y + 36.0 * f32::from(row));
        ui.point_at(entry);
        let _ = ui.simulate([moved(Point::new(entry.x, parent.y))]);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());
        let chosen: Vec<_> = ui
            .into_messages()
            .filter_map(|message| match message {
                Message::ContextAction(Action::NewFromTemplate(generation, index)) => {
                    templates.get(generation, index).map(Path::to_path_buf)
                }
                _ => None,
            })
            .collect();
        assert_eq!(chosen, [templates_dir.path().join(name)], "row {row}");
    }
    Ok(())
}

/// Every row cell starts under its heading: a gap left of it, except in the last column.
fn assert_columns_aligned(tab: &Tab, size: cosmic::iced::Size) -> io::Result<()> {
    let gap = f32::from(cosmic::theme::spacing().space_xxs);
    let alpha = tab
        .items_opt()
        .unwrap()
        .iter()
        .find(|item| item.name == "alpha.txt")
        .unwrap()
        .clone();
    let time = |time| tab.format_time(time).to_string();
    let cells = [
        ("Modified", time(alpha.metadata.modified().unwrap())),
        ("Created", time(alpha.metadata.created().unwrap())),
        ("Type", alpha.type_label()),
        ("Size", crate::format_size(5)),
    ];
    let widths = tab_widths(tab, size);

    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        size,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    for (i, ((heading, value), width)) in cells.iter().zip(widths).enumerate() {
        let heading_x = text_bounds(&mut ui, heading).x;
        let cell = text_bounds(&mut ui, value);
        let expected = if i + 1 < cells.len() { gap } else { 0.0 };
        assert_eq!(heading_x - cell.x, expected, "{heading} at {size:?}");
        assert_eq!(cell.width, width, "{heading} at {size:?}");
    }
    Ok(())
}

fn tab_widths(tab: &Tab, size: cosmic::iced::Size) -> Vec<f32> {
    tab.size_opt.set(Some(size));
    tab.list_columns()
        .columns
        .iter()
        .map(|&(_, width)| width)
        .collect()
}

#[test]
fn all_columns_and_a_resized_name_column_render() -> io::Result<()> {
    let (dir, mut tab) = columns_tab(all_columns())?;
    // So that no other column shows the text of a creation time
    filetime::set_file_mtime(
        dir.path().join("projects"),
        filetime::FileTime::from_unix_time(1_500_000_000, 0),
    )?;
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    let wide = cosmic::iced::Size::new(1100.0, COLUMNS_FRAME.height);
    // Stored widths fit the wide view and are shrunk in the narrower one
    assert_eq!(tab_widths(&tab, wide), [200.0, 200.0, 150.0, 100.0]);
    assert!(tab_widths(&tab, COLUMNS_FRAME).iter().sum::<f32>() < 650.0);
    for size in [wide, COLUMNS_FRAME] {
        assert_columns_aligned(&tab, size)?;
    }

    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    for (name, size) in [("all-columns", wide), ("all-columns-shrunk", COLUMNS_FRAME)] {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            size,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        assert!(ui.find("Folder").is_ok(), "folders are labelled Folder");
        save_render(&mut ui, name);
    }

    // Below 600 px the condensed layout has no header, whatever columns are chosen
    let narrow = cosmic::iced::Size::new(599.0, COLUMNS_FRAME.height);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        narrow,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    for heading in ["Name", "Modified", "Created", "Type", "Size"] {
        assert!(ui.find(heading).is_err(), "{heading} in condensed layout");
    }
    save_render(&mut ui, "condensed");
    drop(ui);

    // The default columns with Name widened by dragging its divider
    tab.config = TabConfig::default();
    let mut driven = ColumnsUi::new(tab);
    let divider = driven.divider("Modified");
    driven.drag(divider, 90.0);
    let tab = driven.tab;
    assert_eq!(tab_widths(&tab, COLUMNS_FRAME), [110.0, 100.0]);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    assert_eq!(text_bounds(&mut ui, "Modified").x, divider.x + 90.0);
    save_render(&mut ui, "resized-name-column");
    Ok(())
}

/// Tree for directory size tests: nested folders, files of distinct sizes
/// and symlinks that must not be followed. The symlink targets live in
/// `_outside`, which has to stay alive so the links resolve during the walk.
struct DirSizeFixture {
    root: TempDir,
    _outside: TempDir,
    /// Sum of regular file sizes below `root`.
    bytes: u64,
    /// Regular files below `root`.
    files: u64,
}

fn dir_size_fixture() -> io::Result<DirSizeFixture> {
    let root = tempfile::tempdir()?;
    let mut bytes = 0;
    let mut files = 0;
    for d in 0..4 {
        let dir = root.path().join(format!("dir{d}")).join("nested");
        fs::create_dir_all(&dir)?;
        for f in 0..25 {
            let len = d * 100 + f + 1;
            fs::write(dir.join(format!("f{f}")), vec![b'x'; len])?;
            fs::write(
                root.path().join(format!("dir{d}/g{f}")),
                vec![b'y'; len * 2],
            )?;
            bytes += (len * 3) as u64;
            files += 2;
        }
    }
    let outside = tempfile::tempdir()?;
    fs::write(outside.path().join("big"), vec![0u8; 100_000])?;
    std::os::unix::fs::symlink(outside.path(), root.path().join("link_dir"))?;
    std::os::unix::fs::symlink(outside.path().join("big"), root.path().join("link"))?;
    Ok(DirSizeFixture {
        root,
        _outside: outside,
        bytes,
        files,
    })
}

/// The walk as it was before progress reporting: regular files only, no symlinks followed.
fn legacy_dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0;
    for entry in walkdir::WalkDir::new(path).into_iter().flatten() {
        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            total += metadata.len();
        }
    }
    total
}

#[tokio::test]
async fn dir_size_reports_monotonic_progress_ending_at_final_size() -> io::Result<()> {
    let fixture = dir_size_fixture()?;
    let (root, bytes, files) = (fixture.root.path(), fixture.bytes, fixture.files);
    // The links resolve now, so counting them would show in the totals.
    assert_eq!(fs::metadata(root.join("link"))?.len(), 100_000);
    assert!(root.join("link_dir/big").is_file());
    let mut seen = Vec::new();
    let total = crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        Duration::ZERO,
        |p| {
            seen.push(p);
            true
        },
    )
    .await
    .expect("walk should finish");

    assert!(!total.incomplete);
    let total = total.progress;
    assert_eq!(total.bytes, bytes);
    assert_eq!(total.bytes, legacy_dir_size(root));
    assert_eq!(total.files, files);
    assert!(
        seen.len() > 10,
        "expected intermediate totals, got {seen:?}"
    );
    assert!(
        seen.iter().any(|p| p.bytes > 0 && p.bytes < total.bytes),
        "expected a partial total"
    );
    for pair in seen.windows(2) {
        assert!(pair[0].bytes <= pair[1].bytes && pair[0].files <= pair[1].files);
    }
    assert_eq!(seen.last(), Some(&total));
    Ok(())
}

#[tokio::test]
async fn dir_size_progress_is_throttled() -> io::Result<()> {
    let fixture = dir_size_fixture()?;
    let root = fixture.root.path();

    // Nothing is due before the interval passes; only the final totals arrive.
    let mut seen = Vec::new();
    let total = crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        Duration::from_secs(3600),
        |p| {
            seen.push(p);
            true
        },
    )
    .await
    .expect("walk should finish");
    assert_eq!(seen, vec![total.progress]);

    // With a short interval the count follows elapsed time, not entries walked.
    let interval = Duration::from_millis(20);
    let mut calls = 0u128;
    let start = Instant::now();
    crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        interval,
        |_| {
            calls += 1;
            true
        },
    )
    .await
    .expect("walk should finish");
    let allowed = start.elapsed().as_millis() / interval.as_millis() + 1; // + final totals
    assert!(calls <= allowed, "{calls} updates in {:?}", start.elapsed());
    Ok(())
}

#[tokio::test]
async fn dir_size_cancelled_count_stops_updates() -> io::Result<()> {
    let fixture = dir_size_fixture()?;
    let root = fixture.root.path();

    // Cancelled before it starts: nothing is sent.
    let controller = crate::operation::Controller::default();
    controller.cancel();
    let mut calls = 0;
    let result = crate::dir_size::calculate_dir_size(root, controller, Duration::ZERO, |_| {
        calls += 1;
        true
    })
    .await;
    assert!(result.is_err());
    assert_eq!(calls, 0);

    // Cancelled after the first update: no more follow.
    let controller = crate::operation::Controller::default();
    let handle = controller.clone();
    let mut calls = 0;
    let result = crate::dir_size::calculate_dir_size(root, controller, Duration::ZERO, |_| {
        calls += 1;
        handle.cancel();
        true
    })
    .await;
    assert!(result.is_err());
    assert_eq!(calls, 1);
    Ok(())
}

#[tokio::test]
async fn dir_size_superseded_count_stops_updates() -> io::Result<()> {
    let fixture = dir_size_fixture()?;
    let root = fixture.root.path();

    // A sink that no longer wants updates ends the walk.
    let mut calls = 0;
    let result = crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        Duration::ZERO,
        |_| {
            calls += 1;
            calls < 3
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(calls, 3);

    // Dropping the receiving end (subscription replaced) is detected on send.
    let (mut sender, receiver) = cosmic::iced::futures::channel::mpsc::channel(1);
    let result = crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        Duration::ZERO,
        |p| super::dir_sizes::send_dir_progress(&mut sender, 0, p),
    )
    .await;
    assert!(
        result.is_ok(),
        "a full but open channel keeps the walk going"
    );
    drop(receiver);

    let (mut sender, receiver) = cosmic::iced::futures::channel::mpsc::channel(1);
    drop(receiver);
    let mut calls = 0;
    let result = crate::dir_size::calculate_dir_size(
        root,
        crate::operation::Controller::default(),
        Duration::ZERO,
        |p| {
            calls += 1;
            super::dir_sizes::send_dir_progress(&mut sender, 0, p)
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(calls, 1);
    Ok(())
}

#[test]
fn directory_size_progress_updates_only_unfinished_folders() -> io::Result<()> {
    let (_fs, mut tab) = tab_click_new(NUM_FILES, NUM_NESTED, NUM_DIRS, NUM_NESTED, NAME_LEN)?;
    let folder = tab
        .items_opt()
        .expect("tab should be populated with items")
        .iter()
        .find(|item| item.countable)
        .expect("a local folder")
        .clone();
    let path = folder.path_opt().expect("path").clone();
    assert_eq!(tab.dir_size(&folder), None, "nothing is counted unasked");

    let calculate = |tab: &mut Tab| {
        tab.update(
            Message::CalculateDirSizes(vec![path.clone()]),
            Modifiers::empty(),
        );
        match tab.dir_size(&folder) {
            Some(&DirSize::Calculating(id, progress)) => (id, progress),
            other => panic!("unexpected {other:?}"),
        }
    };
    let (id, _) = calculate(&mut tab);
    let running = DirProgress {
        bytes: 1500,
        files: 1,
    };
    tab.update(
        Message::DirectorySizeProgress(id, running),
        Modifiers::empty(),
    );
    // Asking again for a folder being counted does not start over
    assert_eq!(calculate(&mut tab), (id, running));

    // Fluent wraps placeables in bidi isolation marks.
    let plain = |s: String| s.replace(['\u{2068}', '\u{2069}'], "");
    let label = plain(running.label());
    assert!(
        label.contains("1.5 kB") || label.contains("1.5 KB"),
        "{label}"
    );
    assert!(
        label.contains("1 file") && !label.contains("1 files"),
        "{label}"
    );
    assert!(plain(DirProgress { bytes: 0, files: 2 }.label()).contains("2 files"));

    let finished = DirSize::Directory {
        counted: DirProgress {
            bytes: 2000,
            files: 2,
        },
        partial: false,
    };
    tab.update(
        Message::DirectorySize(id, finished.clone()),
        Modifiers::empty(),
    );
    tab.update(
        Message::DirectorySizeProgress(id, running),
        Modifiers::empty(),
    );
    assert_eq!(tab.dir_size(&folder), Some(&finished));

    // Counting again ignores what the earlier walk may still deliver
    let (again, progress) = calculate(&mut tab);
    assert_ne!(again, id);
    assert_eq!(progress, DirProgress::default());
    tab.update(Message::DirectorySize(id, finished), Modifiers::empty());
    assert!(matches!(
        tab.dir_size(&folder),
        Some(&DirSize::Calculating(i, _)) if i == again
    ));
    Ok(())
}

/// Runs the subscriptions of a tab the way the application runtime does: new
/// recipes are spawned and the ones no longer returned are cancelled.
pub(crate) struct Subscriptions {
    running: HashMap<u64, (oneshot::Sender<()>, tokio::task::JoinHandle<()>)>,
    cancelled: Vec<tokio::task::JoinHandle<()>>,
    sender: tokio::sync::mpsc::UnboundedSender<Message>,
    pub(crate) messages: tokio::sync::mpsc::UnboundedReceiver<Message>,
}

impl Subscriptions {
    pub(crate) fn new() -> Self {
        let (sender, messages) = tokio::sync::mpsc::unbounded_channel();
        Self {
            running: HashMap::new(),
            cancelled: Vec::new(),
            sender,
            messages,
        }
    }

    pub(crate) fn track(&mut self, subscription: cosmic::iced::Subscription<Message>) {
        let mut alive = Vec::new();
        for recipe in into_recipes(subscription) {
            let mut hasher = SubscriptionHasher::default();
            recipe.hash(&mut hasher);
            let id = hasher.finish();
            alive.push(id);
            if self.running.contains_key(&id) {
                continue;
            }
            let (cancel, mut cancelled) = oneshot::channel();
            let mut stream = recipe.stream(futures::stream::empty().boxed());
            let sender = self.sender.clone();
            let task = tokio::spawn(async move {
                loop {
                    match futures::future::select(&mut cancelled, stream.next()).await {
                        Either::Left(_) | Either::Right((None, _)) => break,
                        Either::Right((Some(message), _)) => {
                            let _ = sender.send(message);
                        }
                    }
                }
            });
            self.running.insert(id, (cancel, task));
        }
        let gone: Vec<u64> = self
            .running
            .keys()
            .filter(|id| !alive.contains(id))
            .copied()
            .collect();
        for id in gone {
            let (_cancel, task) = self.running.remove(&id).expect("running");
            self.cancelled.push(task);
        }
    }

    async fn next(&mut self) -> Message {
        tokio::time::timeout(Duration::from_secs(20), self.messages.recv())
            .await
            .expect("a walk should report")
            .expect("open channel")
    }

    /// Delivers messages until the tab has nothing left to count.
    async fn finish(&mut self, tab: &mut Tab) {
        loop {
            self.track(tab.subscription());
            if !tab.folder_sizes.borrow().is_busy() {
                break;
            }
            let message = self.next().await;
            tab.update(message, Modifiers::empty());
        }
        self.ended().await;
    }

    /// Waits for the tasks of all cancelled subscriptions.
    async fn ended(&mut self) {
        for task in self.cancelled.drain(..) {
            tokio::time::timeout(Duration::from_secs(10), task)
                .await
                .expect("a cancelled task should end")
                .expect("task");
        }
    }
}

/// `folders` with the given number of files of `bytes` each, below a new directory.
fn size_fixture(folders: &[(&str, usize, usize)]) -> io::Result<TempDir> {
    let dir = tempfile::tempdir()?;
    for &(folder, files, bytes) in folders {
        let folder = dir.path().join(folder);
        fs::create_dir_all(&folder)?;
        for file in 0..files {
            fs::write(folder.join(format!("f{file}")), vec![b'x'; bytes])?;
        }
    }
    Ok(dir)
}

/// A tab over `path` with its own walk slots.
fn size_tab(path: &std::path::Path, config: TabConfig) -> Tab {
    let mut tab = Tab::new(
        Location::Path(path.to_owned()),
        config,
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.folder_sizes.get_mut().slots = Arc::new(Semaphore::new(MAX_JOBS));
    rescan(&mut tab);
    tab
}

fn calculate_all(tab: &mut Tab) {
    tab.update(Message::CalculateAllFolderSizes, Modifiers::empty());
}

fn rescan(tab: &mut Tab) {
    let items = tab.location.scan(IconSizes::default()).1;
    tab.set_items(items);
}

fn go_to(tab: &mut Tab, path: &std::path::Path) {
    tab.change_location(&Location::Path(path.to_owned()), None);
    rescan(tab);
}

fn item_named<'a>(tab: &'a Tab, name: &str) -> &'a super::Item {
    tab.items_opt()
        .expect("items")
        .iter()
        .find(|item| item.name == name)
        .expect("listed")
}

fn cell(tab: &Tab, name: &str) -> Option<SizeCell> {
    tab.folder_size_cell(item_named(tab, name))
}

fn counting_names(tab: &Tab) -> Vec<String> {
    let mut names: Vec<_> = tab
        .folder_sizes
        .borrow()
        .counting()
        .into_iter()
        .map(|(_, path)| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn walks_started(tab: &Tab) -> u64 {
    tab.folder_sizes
        .borrow()
        .walks_started
        .load(std::sync::atomic::Ordering::SeqCst)
}

/// A label without the direction marks around translated values.
fn without_marks(mut label: String) -> String {
    label.retain(|c| !matches!(c, '\u{2068}' | '\u{2069}'));
    label
}

/// The status bar summary without direction marks.
fn status(tab: &Tab) -> String {
    without_marks(tab.status_summary().expect("loaded").label())
}

/// Draws the tab and finds the text of the status bar below the files.
fn assert_status_bar(tab: &Tab, space: Option<super::Space>, render: &str) {
    let mut texts = vec![tab.status_summary().expect("loaded").label()];
    texts.extend(space.map(super::Space::label));
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            COLUMNS_FRAME,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        for text in texts {
            let bounds = text_bounds(&mut ui, &text);
            assert!(
                bounds.y > COLUMNS_FRAME.height - 40.0
                    && bounds.y + bounds.height <= COLUMNS_FRAME.height,
                "{text:?} at {bounds:?}"
            );
        }
        save_render(&mut ui, render);
    }
    // Drawn rows would also start thumbnail subscriptions
    for item in tab.items_opt().expect("items") {
        item.state.rect_opt.set(None);
    }
}

/// Draws the Details of the selection, as the pane does, and presses `button`.
fn press_in_details(tab: &Tab, button: &str, shown: &[String], render: &str) -> Message {
    let selected: Vec<_> = tab
        .items_opt()
        .expect("items")
        .iter()
        .filter(|item| item.state.selected)
        .collect();
    let element = match selected[..] {
        [item] => item.preview_view(None, false, tab.dir_size(item), None, None),
        _ => tab.multi_preview_view(None),
    };
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        cosmic::iced::Size::new(360.0, 760.0),
        element,
    );
    for text in shown {
        text_bounds(&mut ui, text);
    }
    save_render(&mut ui, render);
    ui.click(button)
        .unwrap_or_else(|err| panic!("{button:?} should be shown: {err:?}"));
    let mut messages: Vec<Message> = ui.into_messages().collect();
    assert_eq!(messages.len(), 1, "{messages:?}");
    messages.remove(0)
}

fn size_line(size: String) -> String {
    crate::fl!("item-size", size = size)
}

/// Delivers the news of Details walks until none is running.
async fn finish_details(subscriptions: &mut Subscriptions, tab: &mut Tab) {
    loop {
        subscriptions.track(tab.subscription());
        if subscriptions.running.is_empty() {
            break;
        }
        let message = subscriptions.next().await;
        tab.update(message, Modifiers::empty());
    }
    subscriptions.ended().await;
}

fn walk_ids(subscriptions: &Subscriptions) -> Vec<u64> {
    let mut ids: Vec<u64> = subscriptions.running.keys().copied().collect();
    ids.sort_unstable();
    ids
}

#[tokio::test]
async fn details_count_a_folder_only_when_asked() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = size_fixture(&[("a", 1, 100), ("b", 1, 7)])?;
    let a = dir.path().join("a");
    fs::create_dir_all(a.join("nested/deeper"))?;
    fs::write(a.join("nested/two"), vec![0; 200])?;
    fs::write(a.join("nested/deeper/.three"), vec![0; 300])?;
    std::os::unix::fs::symlink(dir.path().join("b"), a.join("link"))?;
    let locked = a.join("nested/locked");
    fs::create_dir(&locked)?;
    fs::write(locked.join("four"), vec![0; 400])?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    // Root reads the folder anyway
    let denied = fs::read_dir(&locked).is_err();

    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    for name in ["a", "b", "a"] {
        click_item(&mut tab, name, Modifiers::empty());
        subscriptions.track(tab.subscription());
        assert!(subscriptions.running.is_empty(), "selecting {name} walked");
        assert_eq!(tab.dir_size(item_named(&tab, name)), None);
    }

    let click = press_in_details(
        &tab,
        &crate::fl!("calculate"),
        &[size_line(crate::fl!("dir-size-not-calculated"))],
        "details-not-calculated",
    );
    tab.update(click, Modifiers::empty());
    subscriptions.track(tab.subscription());
    let walk = walk_ids(&subscriptions);
    assert_eq!(walk.len(), 1, "one click, one walk");
    // Looking elsewhere meanwhile neither stops nor repeats it
    for name in ["b", "a"] {
        click_item(&mut tab, name, Modifiers::empty());
        subscriptions.track(tab.subscription());
        assert_eq!(walk_ids(&subscriptions), walk);
        assert!(subscriptions.cancelled.is_empty());
    }
    finish_details(&mut subscriptions, &mut tab).await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;

    let counted = if denied {
        DirProgress {
            bytes: 600,
            files: 3,
        }
    } else {
        DirProgress {
            bytes: 1000,
            files: 4,
        }
    };
    let result = DirSize::Directory {
        counted,
        partial: denied,
    };
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&result));
    assert_eq!(tab.dir_size(item_named(&tab, "b")), None);
    if denied {
        assert!(result.label().contains("Partial"), "{}", result.label());
    }

    // The result stays through other selections and rescans, with no new walk
    click_item(&mut tab, "b", Modifiers::empty());
    click_item(&mut tab, "a", Modifiers::empty());
    rescan(&mut tab);
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&result));

    let click = press_in_details(
        &tab,
        &crate::fl!("recalculate"),
        &[size_line(result.label())],
        "details-partial",
    );
    tab.update(click, Modifiers::empty());
    finish_details(&mut subscriptions, &mut tab).await;
    let complete = DirSize::Directory {
        counted: DirProgress {
            bytes: 1000,
            files: 4,
        },
        partial: false,
    };
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&complete));

    // Leaving stops a walk, and coming back does not repeat it
    let click = press_in_details(
        &tab,
        &crate::fl!("recalculate"),
        &[size_line(complete.label())],
        "details-complete",
    );
    tab.update(click, Modifiers::empty());
    subscriptions.track(tab.subscription());
    assert_eq!(subscriptions.running.len(), 1);
    let late = subscriptions.next().await;
    go_to(&mut tab, &dir.path().join("b"));
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    subscriptions.ended().await;
    go_to(&mut tab, dir.path());
    tab.update(late, Modifiers::empty());
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(tab.dir_size(item_named(&tab, "a")), None);
    Ok(())
}

#[tokio::test]
async fn details_count_the_selected_folders_with_one_click() -> io::Result<()> {
    let dir = size_fixture(&[("a", 2, 100), ("b", 1, 7)])?;
    fs::write(dir.path().join("c.bin"), vec![0; 1000])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    tab.update(Message::SelectAll, Modifiers::empty());
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());

    let click = press_in_details(
        &tab,
        &crate::fl!("calculate"),
        &[size_line(crate::fl!("dir-size-not-calculated"))],
        "details-multi-not-calculated",
    );
    tab.update(click, Modifiers::empty());
    subscriptions.track(tab.subscription());
    assert_eq!(subscriptions.running.len(), 2);
    finish_details(&mut subscriptions, &mut tab).await;

    let total = DirProgress {
        bytes: 1207,
        files: 4,
    };
    let click = press_in_details(
        &tab,
        &crate::fl!("recalculate"),
        &[size_line(total.counted_label(false))],
        "details-multi-complete",
    );
    match click {
        Message::CalculateDirSizes(paths) => assert_eq!(paths.len(), 2),
        other => panic!("unexpected {other:?}"),
    }
    Ok(())
}

fn click_item(tab: &mut Tab, name: &str, modifiers: Modifiers) {
    let index = tab
        .items_opt()
        .expect("items")
        .iter()
        .position(|item| item.name == name)
        .expect("item");
    tab.update(Message::Click(Some(index)), modifiers);
    tab.update(Message::ClickRelease(Some(index)), modifiers);
}

#[tokio::test]
async fn status_bar_follows_selection_without_counting_folders() -> io::Result<()> {
    let dir = size_fixture(&[("folder", 2, 4000)])?;
    fs::write(dir.path().join("a.bin"), vec![0; 1500])?;
    fs::write(dir.path().join("b.bin"), vec![0; 500])?;
    fs::write(dir.path().join(".hidden"), vec![0; 7000])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());

    assert_eq!(status(&tab), "3 items (≥ 2.0 KB)");
    assert_status_bar(&tab, None, "status-bar-no-selection");

    click_item(&mut tab, "a.bin", Modifiers::empty());
    assert_eq!(status(&tab), "3 items · 1 selected (1.5 KB)");
    assert_status_bar(&tab, None, "status-bar-one-file");

    click_item(&mut tab, "b.bin", Modifiers::CTRL);
    assert_eq!(status(&tab), "3 items · 2 selected (2.0 KB)");

    // Nothing is known about the folder alone, so no size is claimed
    click_item(&mut tab, "folder", Modifiers::empty());
    assert_eq!(status(&tab), "3 items · 1 selected");

    tab.update(Message::SelectAll, Modifiers::empty());
    assert_eq!(status(&tab), "3 items · 3 selected (≥ 2.0 KB)");
    let space = super::Space {
        available: 1_200_000_000_000,
        total: 4_000_000_000_000,
    };
    tab.set_available_space(dir.path().to_path_buf(), Some(space));
    assert_eq!(without_marks(space.label()), "1.2 TB of 4.0 TB available");
    assert_status_bar(&tab, Some(space), "status-bar-all-selected");

    // Selecting started no walk, of the list's kind or of the details pane's
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert!(tab.folder_sizes.borrow().counting().is_empty());
    assert_eq!(walks_started(&tab), 0);
    assert_eq!(tab.dir_size(item_named(&tab, "folder")), None);

    assert!(tab.select_none());
    assert_eq!(status(&tab), "3 items (≥ 2.0 KB)");
    Ok(())
}

#[tokio::test]
async fn status_bar_uses_folder_sizes_that_were_already_counted() -> io::Result<()> {
    let dir = size_fixture(&[("folder", 2, 4000)])?;
    fs::write(dir.path().join("a.bin"), vec![0; 1500])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    calculate_all(&mut tab);
    subscriptions.finish(&mut tab).await;
    assert_eq!(walks_started(&tab), 1);

    assert_eq!(status(&tab), "2 items (9.5 KB)");
    click_item(&mut tab, "folder", Modifiers::empty());
    assert_eq!(status(&tab), "2 items · 1 selected (8.0 KB)");
    tab.update(Message::SelectAll, Modifiers::empty());
    assert_eq!(status(&tab), "2 items · 2 selected (9.5 KB)");
    subscriptions.track(tab.subscription());
    assert!(tab.folder_sizes.borrow().counting().is_empty());
    assert_eq!(walks_started(&tab), 1);
    Ok(())
}

#[test]
fn status_bar_counts_listed_and_selected_hidden_items() -> io::Result<()> {
    let dir = TempDir::new()?;
    fs::write(dir.path().join("shown"), vec![0; 100])?;
    fs::write(dir.path().join(".hidden"), vec![0; 200])?;
    let mut config = TabConfig {
        show_hidden: true,
        ..TabConfig::default()
    };
    let mut tab = size_tab(dir.path(), config);
    assert_eq!(status(&tab), "2 items (300 B)");
    tab.update(Message::SelectAll, Modifiers::empty());

    // File actions would still apply to the hidden file, so it stays counted
    config.show_hidden = false;
    tab.update(Message::Config(config), Modifiers::empty());
    assert_eq!(status(&tab), "1 item · 2 selected (300 B)");
    tab.select_none();
    assert_eq!(status(&tab), "1 item (100 B)");

    fs::remove_file(dir.path().join("shown"))?;
    rescan(&mut tab);
    assert_eq!(status(&tab), "0 items");

    tab.change_location(&Location::Path(dir.path().join("elsewhere")), None);
    assert_eq!(tab.status_summary(), None, "loading");
    Ok(())
}

#[test]
fn status_bar_leaves_a_short_folder_without_scrolling() -> io::Result<()> {
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    for view in [super::View::List, super::View::Grid] {
        let config = TabConfig {
            view,
            ..TabConfig::default()
        };
        let (_dir, tab) = columns_tab(config)?;
        // The grid sizes its spacer from where the items were last drawn
        for _ in 0..2 {
            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                COLUMNS_FRAME,
                tab.view(
                    &key_binds,
                    &modifiers,
                    false,
                    &[],
                    &crate::templates::NO_TEMPLATES,
                ),
            );
            ui.point_at(cosmic::iced::Point::new(400.0, 250.0));
            ui.simulate([cosmic::iced::Event::Mouse(
                cosmic::iced::mouse::Event::WheelScrolled {
                    delta: cosmic::iced::mouse::ScrollDelta::Lines { x: 0.0, y: -10.0 },
                },
            )]);
            for message in ui.into_messages() {
                if let Message::Scroll(viewport) = message {
                    assert_eq!(viewport.absolute_offset().y, 0.0, "{view:?} scrolls");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn available_space_belongs_to_the_shown_folder() -> io::Result<()> {
    let dir = size_fixture(&[("inner", 0, 0)])?;
    let inner = dir.path().join("inner");
    let space = |available| super::Space {
        available,
        total: 10,
    };
    let actual = super::available_space(dir.path()).expect("space");
    assert!(actual.available <= actual.total && actual.total > 0);
    assert_eq!(super::available_space(&dir.path().join("missing")), None);

    let mut tab = size_tab(dir.path(), TabConfig::default());
    assert_eq!(tab.available_space(), None);
    tab.set_available_space(dir.path().to_path_buf(), Some(space(1)));
    assert_eq!(tab.available_space(), Some(space(1)));

    go_to(&mut tab, &inner);
    assert_eq!(tab.available_space(), None, "not asked for this folder");
    tab.set_available_space(inner.clone(), Some(space(2)));
    // A late answer for the folder that was left
    tab.set_available_space(dir.path().to_path_buf(), Some(space(3)));
    assert_eq!(tab.available_space(), Some(space(2)));

    // A later query that gets no answer does not leave the old one
    tab.set_available_space(inner, None);
    assert_eq!(tab.available_space(), None);

    tab.change_location(&Location::Trash, None);
    assert_eq!(tab.available_space(), None);
    Ok(())
}

/// Places the rows 40 px apart in listed order in a view that fits two of them,
/// scrolled to the third.
fn show_third_and_fourth_row(tab: &mut Tab) {
    tab.size_opt.set(Some(cosmic::iced::Size::new(900.0, 80.0)));
    let listed = tab.column_sort().expect("items").into_iter();
    for (row, (_, item)) in (0u8..).zip(listed.filter(|(_, item)| !item.hidden)) {
        item.state.rect_opt.set(Some(cosmic::iced::Rectangle::new(
            cosmic::iced::Point::new(0.0, f32::from(row) * 40.0),
            cosmic::iced::Size::new(900.0, 40.0),
        )));
    }
    tab.scroll_opt = Some(cosmic::iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: 80.0 });
}

#[tokio::test]
async fn folder_sizes_are_counted_only_when_asked() -> io::Result<()> {
    // "few" holds the most bytes and the fewest items
    let dir = size_fixture(&[("few", 1, 5000), ("many", 3, 1)])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    tab.sort_name = HeadingOptions::Size;
    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());
    tab.update(Message::SelectAll, Modifiers::empty());
    rescan(&mut tab);
    subscriptions.track(tab.subscription());

    assert!(subscriptions.running.is_empty());
    assert_eq!(walks_started(&tab), 0);
    assert_eq!(cell(&tab, "few"), None);
    // The column and the order are those of the item counts
    assert_eq!(sorted_names(&tab), ["few", "many"]);
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            COLUMNS_FRAME,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        assert!(ui.find("1 item").is_ok());
        assert!(ui.find("3 items").is_ok());
    }
    // Drawn rows would also start thumbnail subscriptions
    for item in tab.items_opt().expect("items") {
        item.state.rect_opt.set(None);
    }
    Ok(())
}

#[tokio::test]
async fn calculate_selected_counts_only_the_selected_folders() -> io::Result<()> {
    let dir = size_fixture(&[("a", 1, 10), ("b", 1, 20), ("c", 1, 30)])?;
    fs::write(dir.path().join("file"), "x")?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();

    click_item(&mut tab, "file", Modifiers::empty());
    assert!(!tab.can_calculate_folder_sizes(true), "no folder selected");
    click_item(&mut tab, "a", Modifiers::CTRL);
    click_item(&mut tab, "c", Modifiers::CTRL);
    assert!(tab.can_calculate_folder_sizes(true));
    tab.update(Message::CalculateSelectedFolderSizes, Modifiers::empty());
    subscriptions.finish(&mut tab).await;

    assert_eq!(walks_started(&tab), 2);
    assert_eq!(cell(&tab, "a"), Some(SizeCell::Counted(10)));
    assert_eq!(cell(&tab, "b"), None);
    assert_eq!(cell(&tab, "c"), Some(SizeCell::Counted(30)));
    // Folders not asked for have no size to sort by
    tab.sort_name = HeadingOptions::Size;
    tab.sort_direction = false;
    assert_eq!(sorted_names(&tab), ["c", "a", "b", "file"]);

    // Asking again counts again
    fs::write(dir.path().join("a/deeper"), [0; 5])?;
    tab.update(Message::CalculateSelectedFolderSizes, Modifiers::empty());
    subscriptions.finish(&mut tab).await;
    assert_eq!(walks_started(&tab), 4);
    assert_eq!(cell(&tab, "a"), Some(SizeCell::Counted(15)));
    Ok(())
}

#[tokio::test]
async fn calculate_all_includes_offscreen_rows() -> io::Result<()> {
    let dir = size_fixture(&[
        ("a", 1, 1),
        ("b", 1, 2),
        ("c", 1, 3),
        ("d", 1, 4),
        ("e", 1, 5),
        (".hidden", 1, 6),
    ])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    show_third_and_fourth_row(&mut tab);
    // A selection does not narrow All
    tab.select_name("a");
    calculate_all(&mut tab);

    // Visible rows go first and only a few folders are walked at once
    drop(tab.subscription());
    assert_eq!(counting_names(&tab), ["c", "d"]);
    for name in ["a", "b", "e"] {
        assert_eq!(cell(&tab, name), Some(SizeCell::Waiting), "{name}");
    }

    // Without rectangles no thumbnail subscriptions get in the way
    for item in tab.items_opt().expect("items") {
        item.state.rect_opt.set(None);
    }
    let mut subscriptions = Subscriptions::new();
    subscriptions.finish(&mut tab).await;
    for (name, bytes) in [("a", 1), ("b", 2), ("c", 3), ("d", 4), ("e", 5)] {
        assert_eq!(cell(&tab, name), Some(SizeCell::Counted(bytes)), "{name}");
    }
    assert_eq!(walks_started(&tab), 5, "hidden folders are not listed");
    Ok(())
}

#[tokio::test]
async fn sorting_uses_the_counted_bytes_without_counting_again() -> io::Result<()> {
    // As text, "9 B" would come after "10.0 KB"
    let dir = size_fixture(&[("alpha", 1, 10_000), ("beta", 1, 9), ("gamma", 1, 300)])?;
    fs::write(dir.path().join("middle.bin"), vec![0; 500])?;
    let config = TabConfig {
        folders_first: false,
        ..TabConfig::default()
    };
    let mut tab = size_tab(dir.path(), config);
    let mut subscriptions = Subscriptions::new();
    calculate_all(&mut tab);
    subscriptions.finish(&mut tab).await;
    assert_eq!(walks_started(&tab), 3);
    tab.select_name("gamma");

    let ascending = ["beta", "gamma", "middle.bin", "alpha"];
    for direction in [true, false, true] {
        tab.update(
            Message::SetSort(HeadingOptions::Size, direction),
            Modifiers::empty(),
        );
        let mut expected = ascending.to_vec();
        if !direction {
            expected.reverse();
        }
        assert_eq!(sorted_names(&tab), expected);
        subscriptions.track(tab.subscription());
        assert!(subscriptions.running.is_empty());
    }
    tab.update(
        Message::ToggleSort(HeadingOptions::Name),
        Modifiers::empty(),
    );
    tab.update(
        Message::ToggleSort(HeadingOptions::Size),
        Modifiers::empty(),
    );
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(walks_started(&tab), 3);
    assert!(item_named(&tab, "gamma").state.selected);
    Ok(())
}

#[test]
fn size_order_follows_results_and_keeps_selection_and_scroll() -> io::Result<()> {
    let dir = size_fixture(&[("alpha", 0, 0), ("beta", 0, 0), ("gamma", 0, 0)])?;
    fs::write(dir.path().join("middle.bin"), vec![0; 500])?;
    let config = TabConfig {
        folders_first: false,
        ..TabConfig::default()
    };
    let mut tab = size_tab(dir.path(), config);
    tab.update(
        Message::SetSort(HeadingOptions::Size, true),
        Modifiers::empty(),
    );
    calculate_all(&mut tab);
    // Folders without a size are last, in name order
    assert_eq!(sorted_names(&tab), ["middle.bin", "alpha", "beta", "gamma"]);
    tab.select_name("gamma");
    let scroll = cosmic::iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: 40.0 };
    tab.scroll_opt = Some(scroll);

    let finish = |tab: &mut Tab, name: &str, bytes| {
        drop(tab.subscription());
        let (id, _) = tab
            .folder_sizes
            .borrow()
            .counting()
            .into_iter()
            .find(|(_, path)| path.ends_with(name))
            .expect("counting");
        let commands = tab.update(
            Message::FolderSizeCounted(id, FolderSize::Complete(bytes)),
            Modifiers::empty(),
        );
        assert!(commands.is_empty(), "nothing may scroll: {commands:?}");
    };
    finish(&mut tab, "beta", 900);
    assert_eq!(sorted_names(&tab), ["middle.bin", "beta", "alpha", "gamma"]);
    // A running total does not move a folder
    drop(tab.subscription());
    let (id, _) = tab.folder_sizes.borrow().counting()[0].clone();
    tab.update(
        Message::FolderSizeProgress(id, DirProgress { bytes: 1, files: 1 }),
        Modifiers::empty(),
    );
    assert_eq!(sorted_names(&tab), ["middle.bin", "beta", "alpha", "gamma"]);
    finish(&mut tab, "gamma", 100);
    assert_eq!(sorted_names(&tab), ["gamma", "middle.bin", "beta", "alpha"]);
    finish(&mut tab, "alpha", 700);
    assert_eq!(sorted_names(&tab), ["gamma", "middle.bin", "alpha", "beta"]);
    tab.sort_direction = false;
    assert_eq!(sorted_names(&tab), ["beta", "alpha", "middle.bin", "gamma"]);
    tab.config.folders_first = true;
    assert_eq!(sorted_names(&tab), ["beta", "alpha", "gamma", "middle.bin"]);

    assert!(item_named(&tab, "gamma").state.selected);
    assert_eq!(tab.selected_locations().len(), 1);
    assert_eq!(tab.scroll_opt, Some(scroll));
    Ok(())
}

#[test]
fn only_listed_folders_of_local_directories_are_counted() -> io::Result<()> {
    let dir = size_fixture(&[("folder", 1, 1), (".hidden", 1, 1)])?;
    fs::write(dir.path().join("file"), "x")?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let counted = |tab: &mut Tab| {
        calculate_all(tab);
        drop(tab.subscription());
        counting_names(tab)
    };
    assert_eq!(counted(&mut tab), ["folder"]);
    assert_eq!(cell(&tab, "file"), None);

    // A view without a Size column, and one with other windows' modes
    tab.config.view = super::View::Grid;
    assert!(counted(&mut tab).is_empty());
    tab.config.view = super::View::List;
    tab.config.columns.toggle(HeadingOptions::Size);
    assert!(counted(&mut tab).is_empty());
    // The condensed layout shows sizes whatever the columns
    tab.size_opt
        .set(Some(cosmic::iced::Size::new(500.0, 400.0)));
    assert_eq!(counted(&mut tab), ["folder"]);
    tab.size_opt.set(None);
    tab.config.columns.toggle(HeadingOptions::Size);
    tab.mode = super::Mode::Dialog(crate::dialog::DialogKind::OpenFile);
    assert!(counted(&mut tab).is_empty());
    assert!(!tab.can_calculate_folder_sizes(false));
    tab.mode = super::Mode::App;
    assert_eq!(counted(&mut tab), ["folder"]);

    // Virtual and network locations, even with a local path behind them
    let path = tab.location.path_opt().expect("path").clone();
    let local = tab.location.clone();
    for location in [
        Location::Trash,
        Location::Recents,
        Location::Network("smb://host/".into(), "host".into(), Some(path.clone())),
        Location::Search(
            SearchLocation::Path(path.clone()),
            "f".into(),
            false,
            Instant::now(),
        ),
    ] {
        tab.location = location;
        assert!(counted(&mut tab).is_empty(), "{:?}", tab.location);
        assert!(!tab.can_calculate_folder_sizes(false));
    }
    tab.location = local;
    assert_eq!(counted(&mut tab), ["folder"]);
    Ok(())
}

/// A content search tab in `root`, as the application opens it.
fn content_search_tab(root: &Path, term: &str) -> Tab {
    let mut tab = Tab::new(
        Location::Search(
            SearchLocation::Path(root.to_owned()),
            term.into(),
            false,
            Instant::now(),
        ),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    rescan(&mut tab);
    tab
}

#[tokio::test]
async fn a_content_search_tab_finds_text_inside_a_pdf() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path();
    fs::write(
        root.join("minutes.pdf"),
        crate::scan::text_pdf(&["the quarterly ", "budget review"]),
    )?;
    fs::write(root.join("other.pdf"), crate::scan::text_pdf(&["holiday"]))?;
    fs::write(root.join("notes.txt"), "quarterly budget")?;
    let mut tab = content_search_tab(root, "content:\"quarterly budget\"");

    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());
    let mut outcomes = Vec::new();
    loop {
        let message = subscriptions.next().await;
        if let Message::SearchFinished(_, outcome) = &message {
            outcomes.push(*outcome);
        }
        let finished = matches!(message, Message::SearchFinished(..));
        tab.update(message, Modifiers::empty());
        if finished {
            break;
        }
    }
    subscriptions.track(cosmic::iced::Subscription::none());

    let mut found: Vec<_> = tab
        .items_opt()
        .expect("items")
        .iter()
        .map(|item| item.name.clone())
        .collect();
    found.sort();
    assert_eq!(found, ["minutes.pdf", "notes.txt"]);
    assert_eq!(
        outcomes,
        [crate::scan::SearchOutcome::default()],
        "{} should be installed",
        crate::scan::PDF_EXTRACTOR
    );
    assert!(!tab.search_missed_pdfs());
    Ok(())
}

/// Delivers the messages of a search tab until `until` holds after one,
/// and returns whether the search finished on the way.
async fn pump_search(
    subscriptions: &mut Subscriptions,
    tab: &mut Tab,
    until: impl Fn(&Tab) -> bool,
) -> bool {
    let mut finished = false;
    loop {
        let message = subscriptions.next().await;
        finished |= matches!(message, Message::SearchFinished(..));
        tab.update(message, Modifiers::empty());
        if finished || until(tab) {
            return finished;
        }
    }
}

/// Whether the tab's view shows `text`, saved as `render` when given.
fn tab_shows(tab: &Tab, text: &str, render: Option<&str>) -> bool {
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    let shown = ui.find(text).is_ok();
    if let Some(name) = render {
        save_render(&mut ui, name);
    }
    shown
}

#[tokio::test]
async fn files_found_by_their_contents_are_listed_after_those_found_by_name() -> io::Result<()> {
    async fn names(root: &Path) -> Vec<String> {
        let mut tab = content_search_tab(root, "budget");
        let mut subscriptions = Subscriptions::new();
        subscriptions.track(tab.subscription());
        assert!(pump_search(&mut subscriptions, &mut tab, |_| false).await);
        let shown = tab.column_sort().expect("items");
        shown.into_iter().map(|(_, i)| i.name.clone()).collect()
    }
    let dir = TempDir::new()?;
    let put = |name: &str, text: &[u8], age| {
        fs::write(dir.path().join(name), text)?;
        fs::File::options()
            .write(true)
            .open(dir.path().join(name))?
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
    };
    put("budget old.txt", b"-", 900)?;
    put("budget new.txt", b"-", 600)?;
    put("scan.pdf", &crate::scan::text_pdf(&["the budget"]), 300)?;
    put("notes.txt", b"the budget", 0)?;
    put("other.txt", b"nothing", 0)?;
    let by_name = ["budget new.txt", "budget old.txt"];
    let all = [&by_name[..], &["notes.txt", "scan.pdf"]].concat();

    // Tests running at the same time apply their settings to the same process
    let mut turned_off = false;
    for _ in 0..20 {
        super::set_search_contents(false);
        turned_off |= names(dir.path()).await == by_name;
        super::set_search_contents(true);
        if turned_off {
            break;
        }
    }
    assert!(turned_off);
    assert_eq!(names(dir.path()).await, all);
    Ok(())
}

#[tokio::test]
async fn the_matching_line_is_shown_below_a_file_found_by_its_contents() -> io::Result<()> {
    let dir = TempDir::new()?;
    fs::write(dir.path().join("budget.txt"), b"-")?;
    fs::write(
        dir.path().join("notes.txt"),
        b"Agenda\nwe agreed on the Budget for 2027\n",
    )?;
    fs::write(
        dir.path().join("scan.pdf"),
        crate::scan::text_pdf(&["the quarterly budget"]),
    )?;
    let mut tab = content_search_tab(dir.path(), "budget");
    tab.config.view = super::View::List;
    let mut subscriptions = Subscriptions::new();
    super::set_search_contents(true);
    subscriptions.track(tab.subscription());
    assert!(pump_search(&mut subscriptions, &mut tab, |_| false).await);
    tab.size_opt.set(Some(COLUMNS_FRAME));

    let shown = tab.column_sort().expect("items");
    let lines: Vec<_> = shown
        .iter()
        .map(|(_, item)| {
            let line = item.matching_line.as_ref()?;
            Some([&*line.before, &line.found, &line.after].concat())
        })
        .collect();
    assert_eq!(lines[0], None, "found by its name");
    assert!(lines.contains(&Some("we agreed on the Budget for 2027".into())));
    assert!(lines.contains(&Some("the quarterly budget".into())));

    // The rows with a line are taller, and what is clicked is where it is drawn
    tab_shows(&tab, "notes.txt", Some("search-matching-lines"));
    let rects: Vec<_> = shown
        .iter()
        .map(|(_, item)| item.state.rect_opt.get().expect("a place"))
        .collect();
    assert!(rects[1].height > rects[0].height);
    assert_eq!(rects[1].height, rects[2].height);
    for pair in rects.windows(2) {
        assert_eq!(pair[0].y + pair[0].height + 1.0, pair[1].y);
    }
    Ok(())
}

#[tokio::test]
async fn stopping_one_search_keeps_its_results_labelled_and_the_other_running() -> io::Result<()> {
    const STOPPED_FILES: usize = 200;
    const OTHER_FILES: usize = 40;
    // The stopped search reads a few files and is then held until it is stopped
    const READ_BEFORE_STOP: u64 = 5;
    let stopped_dir = TempDir::new()?;
    let other_dir = TempDir::new()?;
    let mut text = vec![b'x'; 4096];
    text.extend_from_slice(b" quarterly budget");
    for i in 0..STOPPED_FILES {
        fs::write(stopped_dir.path().join(format!("a{i}.txt")), &text)?;
    }
    for i in 0..OTHER_FILES {
        fs::write(other_dir.path().join(format!("b{i}.txt")), &text)?;
    }
    let term = "content:\"quarterly budget\"";
    let _hold = crate::scan::SearchHold::after(stopped_dir.path(), READ_BEFORE_STOP);
    let mut stopped = content_search_tab(stopped_dir.path(), term);
    let mut other = content_search_tab(other_dir.path(), term);
    let partial = crate::fl!("search-stopped-partial");
    assert!(stopped.search_activity().is_none(), "not started yet");

    let mut stopped_subscriptions = Subscriptions::new();
    let mut other_subscriptions = Subscriptions::new();
    stopped_subscriptions.track(stopped.subscription());
    other_subscriptions.track(other.subscription());

    // Both run; the one to stop has found something
    let other_finished = pump_search(&mut other_subscriptions, &mut other, |tab| {
        tab.search_activity().is_some()
    })
    .await;
    assert!(!other_finished);
    let stopped_finished = pump_search(&mut stopped_subscriptions, &mut stopped, |tab| {
        tab.search_activity().is_some_and(|search| search.found > 0)
    })
    .await;
    assert!(!stopped_finished, "the search ended before it was stopped");
    let activity = stopped.search_activity().expect("running");
    assert_eq!(
        activity.scope,
        SearchLocation::Path(stopped_dir.path().to_owned())
    );
    assert_eq!(activity.term, term);
    assert!(activity.checked > 0 && activity.read > 0, "{activity:?}");
    let progress = stopped.search_progress_for_test();
    assert!(!tab_shows(&stopped, &partial, None));

    // Stopping it ends its subscription, and only its own
    stopped.update(Message::SearchStop, Modifiers::empty());
    let kept = stopped.items_opt().expect("items").len();
    assert!(
        (1..=READ_BEFORE_STOP as usize).contains(&kept),
        "{kept} results"
    );
    stopped_subscriptions.track(stopped.subscription());
    assert_eq!(stopped_subscriptions.cancelled.len(), 1);
    stopped_subscriptions.ended().await;
    other_subscriptions.track(other.subscription());
    assert!(other_subscriptions.cancelled.is_empty());
    assert!(other.search_activity().is_some());

    // Its reading stops once the files being read are done; what it found stays and is
    // labelled partial
    tokio::time::sleep(Duration::from_millis(200)).await;
    let read = progress.read();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(progress.read(), read, "reading went on after Stop");
    assert!(read < STOPPED_FILES as u64, "{read} files read");
    while let Ok(message) = stopped_subscriptions.messages.try_recv() {
        stopped.update(message, Modifiers::empty());
    }
    assert!(stopped.search_activity().is_none());
    assert!(stopped.search_stopped());
    assert_eq!(stopped.items_opt().expect("items").len(), kept);
    assert!(tab_shows(
        &stopped,
        &partial,
        Some("search-stopped-partial")
    ));
    eprintln!("stopped after reading {read} of {STOPPED_FILES} files, keeping {kept} results");

    // The other search finishes with all its results and no label
    assert!(pump_search(&mut other_subscriptions, &mut other, |_| false).await);
    assert_eq!(other.items_opt().expect("items").len(), OTHER_FILES);
    assert!(other.search_activity().is_none());
    assert!(!other.search_stopped());
    assert!(!tab_shows(&other, &partial, None));
    other_subscriptions.track(cosmic::iced::Subscription::none());
    other_subscriptions.ended().await;

    // A new search there starts unlabelled
    stopped.update(
        Message::Location(content_search_tab(stopped_dir.path(), "content:budget").location),
        Modifiers::empty(),
    );
    stopped.arrive();
    assert!(!stopped.search_stopped());
    assert!(!tab_shows(&stopped, &partial, None));
    Ok(())
}

#[test]
fn a_search_without_a_pdf_extractor_says_so_until_it_is_left() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path();
    fs::write(root.join("notes.txt"), "quarterly budget")?;
    let mut tab = content_search_tab(root, "content:budget");
    let notice = crate::fl!(
        "search-pdf-extractor-missing",
        program = crate::scan::PDF_EXTRACTOR
    );
    let missing = crate::scan::SearchOutcome {
        pdf_extractor_missing: true,
        ..Default::default()
    };
    let shown = |tab: &Tab, render: Option<&str>| {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            COLUMNS_FRAME,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        let shown = ui.find(notice.as_str()).is_ok();
        if let Some(name) = render {
            save_render(&mut ui, name);
        }
        shown
    };
    assert!(!shown(&tab, None));

    // The outcome of an earlier search of the same term is not this one's
    let earlier = Location::Search(
        SearchLocation::Path(root.to_owned()),
        "content:budget".into(),
        false,
        Instant::now() - Duration::from_secs(1),
    );
    tab.update(
        Message::SearchFinished(earlier, missing),
        Modifiers::empty(),
    );
    assert!(!shown(&tab, None));

    tab.update(
        Message::SearchFinished(tab.location.clone(), missing),
        Modifiers::empty(),
    );
    assert!(shown(&tab, Some("search-pdf-extractor-missing")));

    // Another location, and a new search, start without it
    go_to(&mut tab, root);
    assert!(!shown(&tab, None));
    tab.update(
        Message::Location(content_search_tab(root, "content:budget").location),
        Modifiers::empty(),
    );
    assert!(!shown(&tab, None));
    Ok(())
}

/// Something the user does to a tab, given another folder to go to.
type Leave = fn(&mut Tab, &std::path::Path);

#[tokio::test]
async fn leaving_and_closing_cancel_all_walks_and_returning_starts_none() -> io::Result<()> {
    let dir = size_fixture(&[("one", 400, 1), ("two", 400, 1), ("three", 400, 1)])?;
    let elsewhere = size_fixture(&[("other", 1, 1)])?;
    let leave: [(&str, Leave, Leave); 3] = [
        (
            "navigate",
            |tab, elsewhere| {
                tab.update(
                    Message::Location(Location::Path(elsewhere.to_owned())),
                    Modifiers::empty(),
                );
                tab.arrive();
                rescan(tab);
            },
            |tab, _| {
                tab.update(Message::GoPrevious, Modifiers::empty());
                tab.arrive();
                rescan(tab);
            },
        ),
        (
            "grid view",
            |tab, _| tab.config.view = super::View::Grid,
            |tab, _| tab.config.view = super::View::List,
        ),
        (
            "hidden Size column",
            |tab, _| tab.config.columns.toggle(HeadingOptions::Size),
            |tab, _| tab.config.columns.toggle(HeadingOptions::Size),
        ),
    ];

    for action in leave.iter().map(Some).chain([None]) {
        let name = action.map_or("close", |(name, ..)| name);
        let mut tab = size_tab(dir.path(), TabConfig::default());
        tab.folder_sizes.get_mut().throttle = Duration::from_millis(50);
        let slots = tab.folder_sizes.borrow().slots.clone();
        let mut subscriptions = Subscriptions::new();
        calculate_all(&mut tab);
        subscriptions.track(tab.subscription());
        assert_eq!(subscriptions.running.len(), MAX_JOBS, "{name}");
        tokio::time::timeout(Duration::from_secs(10), async {
            while slots.available_permits() > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("both walks should be under way");

        let tab = match action {
            Some((_, away, _)) => {
                away(&mut tab, elsewhere.path());
                // Noticed at the latest when the subscriptions are next built
                subscriptions.track(tab.subscription());
                assert!(!tab.folder_sizes.borrow().is_busy(), "{name}");
                Some(tab)
            }
            None => {
                drop(tab);
                subscriptions.track(cosmic::iced::Subscription::none());
                None
            }
        };
        // The walker threads end by the tab's own doing, long before the 5 s or
        // more that their folders take at this pace.
        tokio::time::timeout(Duration::from_secs(2), async {
            while slots.available_permits() < MAX_JOBS {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: walks should be cancelled"));

        // And no task is left behind
        assert!(subscriptions.running.is_empty(), "{name}");
        assert_eq!(subscriptions.cancelled.len(), MAX_JOBS, "{name}");
        subscriptions.ended().await;

        if let (Some((_, _, back)), Some(mut tab)) = (action, tab) {
            back(&mut tab, elsewhere.path());
            subscriptions.track(tab.subscription());
            assert!(subscriptions.running.is_empty(), "{name}: returned");
            for folder in ["one", "two", "three"] {
                assert_eq!(cell(&tab, folder), None, "{name}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn counted_sizes_are_forgotten_on_leaving_and_returning_starts_nothing() -> io::Result<()> {
    let dir = size_fixture(&[("one/inner", 1, 10), ("two", 1, 20)])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    calculate_all(&mut tab);
    subscriptions.finish(&mut tab).await;
    assert_eq!(walks_started(&tab), 2);

    // Another tab at the same folder has no part in them
    let other = size_tab(dir.path(), TabConfig::default());
    assert_eq!(cell(&other, "one"), None);

    go_to(&mut tab, &dir.path().join("one"));
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(cell(&tab, "inner"), None);
    go_to(&mut tab, dir.path());
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(cell(&tab, "one"), None);
    assert_eq!(cell(&tab, "two"), None);

    // So does Reload
    calculate_all(&mut tab);
    subscriptions.finish(&mut tab).await;
    tab.update(Message::Reload, Modifiers::empty());
    rescan(&mut tab);
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(cell(&tab, "one"), None);
    assert_eq!(walks_started(&tab), 4);
    Ok(())
}

#[tokio::test]
async fn a_changed_folder_loses_its_size_and_a_running_count_starts_over() -> io::Result<()> {
    let dir = size_fixture(&[("changing/deeper", 2, 100), ("steady", 1, 10)])?;
    let root = dir.path().canonicalize()?;
    let mut tab = size_tab(&root, TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    calculate_all(&mut tab);
    subscriptions.finish(&mut tab).await;
    assert_eq!(walks_started(&tab), 2);

    // A new listing of the same folder keeps the sizes
    rescan(&mut tab);
    assert_eq!(cell(&tab, "changing"), Some(SizeCell::Counted(200)));

    // Deep enough that the modification time of "changing" stays as it was
    let new = root.join("changing/deeper/new");
    fs::write(&new, [0; 50])?;
    tab.folder_sizes.get_mut().invalidate(&new);
    rescan(&mut tab);
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty(), "nothing was asked for");
    assert_eq!(cell(&tab, "changing"), None);
    assert_eq!(cell(&tab, "steady"), Some(SizeCell::Counted(10)));

    // A change during the walk: the folder is still wanted, as it is now
    calculate_all(&mut tab);
    drop(tab.subscription());
    let stale = tab.folder_sizes.borrow().counting();
    tab.folder_sizes.get_mut().invalidate(&new);
    tab.folder_sizes.get_mut().restart_outdated();
    assert_eq!(cell(&tab, "changing"), Some(SizeCell::Waiting));
    for (id, path) in stale {
        if path.ends_with("changing") {
            tab.update(
                Message::FolderSizeCounted(id, FolderSize::Complete(1)),
                Modifiers::empty(),
            );
            assert_eq!(cell(&tab, "changing"), Some(SizeCell::Waiting));
        }
    }
    subscriptions.finish(&mut tab).await;
    assert_eq!(cell(&tab, "changing"), Some(SizeCell::Counted(250)));

    // A folder that is gone takes its walk with it
    calculate_all(&mut tab);
    fs::remove_dir_all(root.join("steady"))?;
    rescan(&mut tab);
    subscriptions.finish(&mut tab).await;
    assert_eq!(cell(&tab, "changing"), Some(SizeCell::Counted(250)));
    Ok(())
}

/// Draws the list at `size` and checks that each of `texts` is on it.
fn assert_listed(tab: &Tab, size: cosmic::iced::Size, texts: &[String], render: &str) {
    tab.size_opt.set(Some(size));
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            size,
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        for text in texts {
            assert!(ui.find(text.as_str()).is_ok(), "{render}: {text}");
        }
        save_render(&mut ui, render);
    }
    // Drawn rows would also start thumbnail subscriptions
    for item in tab.items_opt().expect("items") {
        item.state.rect_opt.set(None);
    }
}

#[tokio::test]
async fn stopping_keeps_finished_totals_and_marks_the_other_rows() -> io::Result<()> {
    let dir = size_fixture(&[
        ("a-done", 1, 4321),
        ("b-running", 400, 10),
        ("c-running", 400, 10),
        ("d-waiting", 1, 30),
    ])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    // Keeps the 400 files of the middle folders busy while the first finishes
    tab.folder_sizes.get_mut().throttle = Duration::from_millis(40);
    let slots = tab.folder_sizes.borrow().slots.clone();
    let mut subscriptions = Subscriptions::new();
    assert!(!tab.can_stop_folder_sizes(), "nothing to stop yet");
    calculate_all(&mut tab);
    loop {
        subscriptions.track(tab.subscription());
        if cell(&tab, "a-done") == Some(SizeCell::Counted(4321))
            && matches!(cell(&tab, "b-running"), Some(SizeCell::Counting(bytes)) if bytes > 0)
            && matches!(cell(&tab, "c-running"), Some(SizeCell::Counting(_)))
        {
            break;
        }
        let message = subscriptions.next().await;
        tab.update(message, Modifiers::empty());
    }
    assert_eq!(cell(&tab, "d-waiting"), Some(SizeCell::Waiting));
    assert!(tab.can_stop_folder_sizes());
    let late = tab.folder_sizes.borrow().counting();
    let started = walks_started(&tab);

    tab.update(Message::StopFolderSizes, Modifiers::empty());

    let assert_stopped = |tab: &Tab| {
        assert_eq!(cell(tab, "a-done"), Some(SizeCell::Counted(4321)));
        for name in ["b-running", "c-running", "d-waiting"] {
            assert_eq!(cell(tab, name), Some(SizeCell::Stopped), "{name}");
        }
    };
    assert_stopped(&tab);
    assert!(!tab.can_stop_folder_sizes());
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    // The walker threads end long before their folders would be done
    tokio::time::timeout(Duration::from_secs(2), async {
        while slots.available_permits() < MAX_JOBS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the walks should be cancelled");
    subscriptions.ended().await;

    // Messages that were on their way change nothing
    while let Ok(message) = subscriptions.messages.try_recv() {
        tab.update(message, Modifiers::empty());
    }
    for (id, _) in late {
        tab.update(
            Message::FolderSizeCounted(id, FolderSize::Complete(1)),
            Modifiers::empty(),
        );
    }
    // Nor does a new listing of the folder, or a look at another view
    rescan(&mut tab);
    tab.config.view = super::View::Grid;
    subscriptions.track(tab.subscription());
    tab.config.view = super::View::List;
    subscriptions.track(tab.subscription());
    assert!(subscriptions.running.is_empty());
    assert_eq!(walks_started(&tab), started);
    assert_stopped(&tab);

    // The marked rows have no size to sort by, and the total says it lacks them
    tab.sort_name = HeadingOptions::Size;
    tab.sort_direction = true;
    assert_eq!(
        sorted_names(&tab),
        ["a-done", "b-running", "c-running", "d-waiting"]
    );
    assert!(status(&tab).contains("≥ 4.3 KB"), "{}", status(&tab));
    let stopped = SizeCell::Stopped.label(false);
    assert_listed(
        &tab,
        COLUMNS_FRAME,
        &[stopped.clone(), crate::format_size(4321)],
        "folder-sizes-stopped",
    );

    // In bytes, with a total of terabytes, as wide and as narrow as the columns go
    tab.config.exact_sizes = true;
    let exact = |bytes| crate::size_label(bytes, true);
    for (width, render) in [
        (900.0, "folder-sizes-bytes"),
        (600.0, "folder-sizes-bytes-narrow"),
    ] {
        let size = cosmic::iced::Size::new(width, 420.0);
        assert_listed(&tab, size, &[stopped.clone(), exact(4321)], render);
    }

    // Asking again counts the marked folders after all
    tab.folder_sizes.get_mut().throttle = Duration::ZERO;
    click_item(&mut tab, "b-running", Modifiers::empty());
    click_item(&mut tab, "d-waiting", Modifiers::CTRL);
    tab.update(Message::CalculateSelectedFolderSizes, Modifiers::empty());
    subscriptions.finish(&mut tab).await;
    assert_eq!(cell(&tab, "a-done"), Some(SizeCell::Counted(4321)));
    assert_eq!(cell(&tab, "b-running"), Some(SizeCell::Counted(4000)));
    assert_eq!(cell(&tab, "c-running"), Some(SizeCell::Stopped));
    assert_eq!(cell(&tab, "d-waiting"), Some(SizeCell::Counted(30)));

    // A very large total, delivered as a walk would, is still drawn whole
    let large = 1_999_999_999_999;
    click_item(&mut tab, "c-running", Modifiers::empty());
    tab.update(Message::CalculateSelectedFolderSizes, Modifiers::empty());
    drop(tab.subscription());
    let (id, _) = tab.folder_sizes.borrow().counting()[0].clone();
    tab.update(
        Message::FolderSizeCounted(id, FolderSize::Partial(large)),
        Modifiers::empty(),
    );
    assert_listed(
        &tab,
        cosmic::iced::Size::new(600.0, 420.0),
        &[SizeCell::Partial(large).label(true), exact(30)],
        "folder-sizes-bytes-large",
    );

    // Leaving forgets sizes and marks alike
    let elsewhere = size_fixture(&[("other", 1, 1)])?;
    go_to(&mut tab, elsewhere.path());
    go_to(&mut tab, dir.path());
    assert_eq!(cell(&tab, "c-running"), None);
    Ok(())
}

#[tokio::test]
async fn folder_sizes_render_counted_counting_and_unreadable_rows() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = size_fixture(&[
        ("a-counted", 3, 4000),
        ("b-counting", 500, 1000),
        ("c-unreadable", 1, 1),
        ("d-partly-readable", 2, 700),
    ])?;
    fs::create_dir(dir.path().join("d-partly-readable/locked"))?;
    let locked = [
        dir.path().join("c-unreadable"),
        dir.path().join("d-partly-readable/locked"),
    ];
    for path in &locked {
        fs::set_permissions(path, fs::Permissions::from_mode(0o000))?;
    }
    // Root reads anything
    let privileged = fs::read_dir(&locked[0]).is_ok();

    let mut tab = size_tab(dir.path(), TabConfig::default());
    calculate_all(&mut tab);
    // Keeps the 500 files of "b-counting" busy for seconds while the others finish
    tab.folder_sizes.get_mut().throttle = Duration::from_millis(40);
    let mut subscriptions = Subscriptions::new();
    loop {
        subscriptions.track(tab.subscription());
        let done = |name| {
            matches!(
                cell(&tab, name),
                Some(SizeCell::Counted(_) | SizeCell::Partial(_) | SizeCell::Unknown)
            )
        };
        if done("a-counted")
            && done("c-unreadable")
            && done("d-partly-readable")
            && matches!(cell(&tab, "b-counting"), Some(SizeCell::Counting(bytes)) if bytes > 0)
        {
            break;
        }
        let message = subscriptions.next().await;
        tab.update(message, Modifiers::empty());
    }
    for path in &locked {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }

    assert_eq!(cell(&tab, "a-counted"), Some(SizeCell::Counted(12_000)));
    if !privileged {
        assert_eq!(cell(&tab, "c-unreadable"), Some(SizeCell::Unknown));
        assert_eq!(
            cell(&tab, "d-partly-readable"),
            Some(SizeCell::Partial(1400))
        );
    }
    let labels: Vec<_> = [
        "a-counted",
        "b-counting",
        "c-unreadable",
        "d-partly-readable",
    ]
    .map(|name| cell(&tab, name).expect("a size cell").label(false))
    .into();
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    for label in &labels {
        assert!(ui.find(label.as_str()).is_ok(), "{label}");
    }
    save_render(&mut ui, "folder-sizes");
    drop(ui);

    // Closing the tab ends the walk that is still running
    drop(tab);
    subscriptions.track(cosmic::iced::Subscription::none());
    subscriptions.ended().await;
    Ok(())
}

#[tokio::test]
async fn details_forget_changed_counts_and_ignore_late_results() -> io::Result<()> {
    let dir = size_fixture(&[("a", 1, 1000), ("b", 1, 2000)])?;
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let mut subscriptions = Subscriptions::new();
    click_item(&mut tab, "a", Modifiers::empty());
    let click = press_in_details(
        &tab,
        &crate::fl!("calculate"),
        &[size_line(crate::fl!("dir-size-not-calculated"))],
        "task24-before-count",
    );
    tab.update(click, Modifiers::empty());
    finish_details(&mut subscriptions, &mut tab).await;
    let original = tab.dir_size(item_named(&tab, "a")).unwrap().clone();
    assert_eq!(status(&tab), "2 items · 1 selected (1.0 KB)");
    assert_status_bar(&tab, None, "task24-counted-status");

    // A different folder changed and the user refreshed the listing.
    fs::write(b.join("extra"), [1; 7])?;
    tab.invalidate_dir_sizes(&b.join("extra"));
    tab.update(Message::Reload, Modifiers::empty());
    rescan(&mut tab);
    click_item(&mut tab, "a", Modifiers::empty());
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&original));
    assert!(tab.dir_size_subscriptions().next().is_none());

    fs::write(a.join("extra"), [1; 3000])?;
    tab.invalidate_dir_sizes(&a.join("extra"));
    assert_eq!(status(&tab), "2 items · 1 selected");
    assert_status_bar(&tab, None, "task24-invalidated-status");
    let click = press_in_details(
        &tab,
        &crate::fl!("calculate"),
        &[size_line(crate::fl!("dir-size-not-calculated"))],
        "task24-invalidated-details",
    );
    assert!(tab.dir_size_subscriptions().next().is_none());

    tab.update(click, Modifiers::empty());
    let id = match tab.dir_size(item_named(&tab, "a")) {
        Some(DirSize::Calculating(id, _)) => *id,
        other => panic!("expected walk, got {other:?}"),
    };
    subscriptions.track(tab.subscription());
    fs::remove_file(a.join("extra"))?;
    tab.invalidate_dir_sizes(&a.join("extra"));
    subscriptions.track(tab.subscription());
    subscriptions.ended().await;
    tab.update(Message::DirectorySize(id, original), Modifiers::empty());
    assert_eq!(tab.dir_size(item_named(&tab, "a")), None);
    assert!(tab.dir_size_subscriptions().next().is_none());

    fs::write(a.join("new"), [0; 3000])?;
    tab.update(
        Message::CalculateDirSizes(vec![a.clone()]),
        Modifiers::empty(),
    );
    finish_details(&mut subscriptions, &mut tab).await;
    let result = DirSize::Directory {
        counted: DirProgress {
            bytes: 4000,
            files: 2,
        },
        partial: false,
    };
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&result));
    assert_eq!(status(&tab), "2 items · 1 selected (4.0 KB)");
    assert_status_bar(&tab, None, "task24-recounted-status");
    press_in_details(
        &tab,
        &crate::fl!("recalculate"),
        &[size_line(result.label())],
        "task24-recounted-details",
    );

    // A changed folder discovered on explicit reload also loses its count.
    fs::remove_file(a.join("new"))?;
    tab.update(Message::Reload, Modifiers::empty());
    rescan(&mut tab);
    assert_eq!(tab.dir_size(item_named(&tab, "a")), None);
    assert!(tab.dir_size_subscriptions().next().is_none());
    Ok(())
}

#[test]
fn details_counts_survive_refreshing_the_same_search() -> io::Result<()> {
    let dir = size_fixture(&[("a", 1, 1000), ("b", 1, 2000)])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let search = |term: &str| {
        Location::Search(
            SearchLocation::Path(dir.path().to_path_buf()),
            term.to_owned(),
            false,
            std::time::Instant::now(),
        )
    };
    let folder = item_named(&tab, "a").clone();
    tab.change_location(&search("a"), None);
    tab.update(
        Message::CalculateDirSizes(vec![dir.path().join("a")]),
        Modifiers::empty(),
    );
    let running = tab.dir_size(&folder).unwrap().clone();
    tab.invalidate_dir_sizes(&dir.path().join("b"));
    tab.change_location(&search("a"), None);
    assert_eq!(tab.dir_size(&folder), Some(&running));
    tab.change_location(&search("b"), None);
    assert_eq!(tab.dir_size(&folder), None);
    Ok(())
}

#[test]
fn details_counts_survive_a_rescan_through_a_folder_link() -> io::Result<()> {
    let dir = size_fixture(&[("a", 1, 1000), ("b", 1, 2000)])?;
    let links = TempDir::new()?;
    let alias = links.path().join("alias");
    std::os::unix::fs::symlink(dir.path(), &alias)?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    // The initial scan from open_tab_entity uses the supplied location.
    let (parent, items) = Location::Path(alias.clone()).scan(IconSizes::default());
    tab.parent_item_opt = parent;
    tab.set_items(items);
    tab.update(
        Message::CalculateDirSizes(vec![alias.join("a")]),
        Modifiers::empty(),
    );
    let running = tab.dir_size(item_named(&tab, "a")).unwrap().clone();
    rescan(&mut tab);
    assert_eq!(tab.dir_size(item_named(&tab, "a")), Some(&running));
    tab.invalidate_dir_sizes(&dir.path().join("a/f0"));
    assert_eq!(tab.dir_size(item_named(&tab, "a")), None);
    Ok(())
}

#[tokio::test]
async fn details_current_folder_count_checks_the_refreshed_child_listing() -> io::Result<()> {
    let dir = size_fixture(&[("photos", 1, 1000)])?;
    fs::write(dir.path().join(".hidden-file"), [])?;
    let mut tab = size_tab(dir.path(), TabConfig::default());
    let links = TempDir::new()?;
    let alias = links.path().join("project");
    std::os::unix::fs::symlink(dir.path(), &alias)?;
    // The first scan can still use the shortcut even though the tab is canonical.
    let (parent, items) = Location::Path(alias.clone()).scan(IconSizes::default());
    tab.parent_item_opt = parent;
    tab.set_items(items);
    tab.update(Message::CalculateDirSizes(vec![alias]), Modifiers::empty());
    let mut subscriptions = Subscriptions::new();
    finish_details(&mut subscriptions, &mut tab).await;
    let original = tab
        .dir_size(tab.parent_item_opt.as_ref().unwrap())
        .unwrap()
        .clone();

    tab.update(Message::Reload, Modifiers::empty());
    let (parent, items) = tab.location.scan(IconSizes::default());
    tab.parent_item_opt = parent;
    tab.set_items(items);
    assert_eq!(
        tab.dir_size(tab.parent_item_opt.as_ref().unwrap()),
        Some(&original)
    );

    for show_hidden in [true, false] {
        let mut config = tab.config;
        config.show_hidden = show_hidden;
        tab.update(Message::Config(config), Modifiers::empty());
        tab.update(
            Message::ToggleSort(HeadingOptions::Name),
            Modifiers::empty(),
        );
        rescan(&mut tab);
        assert_eq!(
            tab.dir_size(tab.parent_item_opt.as_ref().unwrap()),
            Some(&original)
        );
        assert!(tab.dir_size_subscriptions().next().is_none());
    }

    // The root's own date stays the same when a child folder gains an item.
    let modified = fs::metadata(dir.path())?.modified()?;
    fs::write(dir.path().join("photos/new"), [0; 3000])?;
    assert_eq!(fs::metadata(dir.path())?.modified()?, modified);
    tab.update(Message::Reload, Modifiers::empty());
    let (parent, items) = tab.location.scan(IconSizes::default());
    tab.parent_item_opt = parent;
    tab.set_items(items);
    assert_eq!(tab.dir_size(tab.parent_item_opt.as_ref().unwrap()), None);
    assert!(tab.dir_size_subscriptions().next().is_none());

    tab.update(
        Message::CalculateDirSizes(vec![dir.path().to_owned()]),
        Modifiers::empty(),
    );
    finish_details(&mut subscriptions, &mut tab).await;
    assert_eq!(
        tab.dir_size(tab.parent_item_opt.as_ref().unwrap()),
        Some(&DirSize::Directory {
            counted: DirProgress {
                bytes: 4000,
                files: 3
            },
            partial: false,
        })
    );
    Ok(())
}
