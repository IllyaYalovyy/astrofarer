//! HEIC, HEIF and AVIF images are shown upright on a desktop without a thumbnail helper for them.

use super::*;
use crate::config::IconSizes;
use crate::config::ThumbCfg;
use crate::item::ItemThumbnail;
use crate::tab::tests::Subscriptions;
use cosmic::iced::futures::StreamExt;
use image::RgbaImage;
use std::os::unix::fs::MetadataExt;
use std::process::Command as Process;

/// Tells the child process its scratch folder.
const ROOT_VAR: &str = "ASTROFARER_HEIF_PHOTO_ROOT";

/// Places in `portrait.heic` and their colors.
const PORTRAIT: [(&str, (u32, u32), [u8; 3]); 5] = [
    ("sun", (30, 30), [250, 220, 40]),
    ("sky", (90, 30), [90, 150, 230]),
    ("house", (90, 100), [200, 30, 30]),
    ("sky beside the house", (30, 100), [90, 150, 230]),
    ("ground", (30, 145), [40, 140, 50]),
];
/// Places in `landscape.heif` and their colors.
const LANDSCAPE: [(&str, (u32, u32), [u8; 3]); 4] = [
    ("moon", (200, 30), [255, 255, 255]),
    ("mountain", (50, 70), [20, 20, 20]),
    ("sky", (130, 60), [240, 140, 60]),
    ("water", (120, 105), [30, 60, 160]),
];

/// Places in `badge.avif` and their colors. The transparent ones have no color of their own.
const BADGE: [(&str, (u32, u32), [u8; 4]); 5] = [
    ("disc", (40, 40), [200, 30, 30, 255]),
    ("square", (120, 40), [40, 140, 50, 128]),
    ("corner", (2, 2), [0; 4]),
    ("between the disc and the square", (80, 40), [0; 4]),
    ("other corner", (157, 77), [0; 4]),
];

#[test]
fn photos_are_shown_without_a_thumbnail_helper() {
    run_alone("photos_in_a_process_of_its_own");
}

#[test]
fn avif_images_are_shown_without_a_thumbnail_helper() {
    run_alone("avif_images_in_a_process_of_its_own");
}

/// Runs the ignored `test` of this module in a process with an empty cache and no helpers.
fn run_alone(test: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let system = path.join("system");
    fs::create_dir_all(system.join("mime")).unwrap();
    fs::write(
        system.join("mime/globs2"),
        "50:image/heif:*.heic\n50:image/heif:*.heif\n50:image/avif:*.avif\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("/usr/share/icons", system.join("icons")).unwrap();
    // Helpers and types are read once per process
    let output = Process::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg(format!("app::heif_photo_tests::{test}"))
        .env(ROOT_VAR, path)
        .env("XDG_CACHE_HOME", path.join("cache"))
        .env("XDG_DATA_HOME", path.join("data"))
        .env("XDG_DATA_DIRS", system)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Checks the shape of `picture`, which may be scaled, and the `places` of a photo of `size`.
fn assert_shows(picture: &RgbaImage, size: (u32, u32), places: &[(&str, (u32, u32), [u8; 3])]) {
    let (width, height) = picture.dimensions();
    assert_eq!(width * size.1, height * size.0, "{width}x{height}");
    for (place, (x, y), color) in places {
        let pixel = picture.get_pixel(x * width / size.0, y * height / size.1).0;
        assert!(
            pixel.iter().zip(color).all(|(a, b)| a.abs_diff(*b) <= 12),
            "{place}: {pixel:?} instead of {color:?}"
        );
    }
}

fn draw(tab: &Tab) -> iced_test::simulator::Snapshot {
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut window = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        cosmic::iced::Size::new(700.0, 300.0),
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    window.snapshot(&cosmic::Theme::dark()).unwrap()
}

fn index(tab: &Tab, name: &str) -> usize {
    let mut items = tab.items_opt().unwrap().iter();
    items.position(|item| item.name == name).unwrap()
}

/// Selects the item called `name` with a click.
fn select(tab: &mut Tab, name: &str) {
    let index = index(tab, name);
    tab.update(tab::Message::Click(Some(index)), Modifiers::empty());
    tab.update(tab::Message::ClickRelease(Some(index)), Modifiers::empty());
}

/// A tab with the grid of `dir`, still without thumbnails.
fn photo_tab(dir: &Path) -> Tab {
    let mut tab = Tab::new(
        Location::Path(dir.to_path_buf()),
        TabConfig::default(),
        // The landscape takes 0.4 MB to decode, more than the share of each worker
        ThumbCfg {
            jobs: 4.try_into().unwrap(),
            max_mem_mb: 1.try_into().unwrap(),
            ..ThumbCfg::default()
        },
        None,
        widget::Id::unique(),
        None,
    );
    tab.config.view = tab::View::Grid;
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    tab
}

fn next_message(
    runtime: &tokio::runtime::Runtime,
    subscriptions: &mut Subscriptions,
) -> tab::Message {
    let message = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), subscriptions.messages.recv()).await
    });
    message.expect("a thumbnail never came").unwrap()
}

/// Shows `tab` until all its items have a thumbnail.
fn load_thumbnails(runtime: &tokio::runtime::Runtime, tab: &mut Tab) {
    let mut subscriptions = Subscriptions::new();
    loop {
        // Drawing the grid tells the tab which items want a thumbnail
        draw(tab);
        subscriptions.track(tab.subscription());
        let items = tab.items_opt().unwrap();
        if items.iter().all(|item| item.thumbnail_opt.is_some()) {
            break;
        }
        let message = next_message(runtime, &mut subscriptions);
        tab.update(message, Modifiers::empty());
    }
}

/// Runs `commands` and returns the picture they decode for the gallery.
fn decode(runtime: &tokio::runtime::Runtime, commands: Vec<tab::Command>) -> Option<RgbaImage> {
    commands.into_iter().find_map(|command| {
        let tab::Command::Iced(task) = command else {
            return None;
        };
        let mut actions = cosmic::iced::runtime::task::into_stream(task.0)?;
        match runtime.block_on(actions.next())? {
            cosmic::iced::runtime::Action::Output(tab::Message::ImageDecoded(
                _,
                width,
                height,
                pixels,
                ..,
            )) => RgbaImage::from_raw(width, height, pixels),
            _ => None,
        }
    })
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn photos_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    // As the app does when it starts
    heifer::image_crate::register_image_decoder_hooks();
    let dir = root.join("photos");
    fs::create_dir(&dir).unwrap();
    let portrait = include_bytes!("../../samples/photo/portrait.heic");
    let landscape = include_bytes!("../../samples/photo/landscape.heif");
    for (name, content) in [
        ("cut.heic", &portrait[..portrait.len() / 2]),
        ("landscape.heif", landscape),
        ("portrait.heic", portrait),
    ] {
        fs::write(dir.join(name), content).unwrap();
    }

    let whole = root.join("whole");
    fs::create_dir(&whole).unwrap();
    fs::write(whole.join("landscape.heif"), landscape).unwrap();
    fs::write(whole.join("portrait.heic"), portrait).unwrap();

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut tab = photo_tab(&dir);
    load_thumbnails(&runtime, &mut tab);
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let path = PathBuf::from(artifacts).join("heif-folder.png");
        draw(&tab).matches_image(path).unwrap();
    }

    for (name, size, places) in [
        ("portrait.heic", (120, 160), &PORTRAIT[..]),
        ("landscape.heif", (240, 120), &LANDSCAPE[..]),
    ] {
        let items = tab.items_opt().unwrap();
        let thumbnail = &items[index(&tab, name)].thumbnail_opt;
        let Some(ItemThumbnail::Image(widget::image::Handle::Path(_, file), _)) = thumbnail else {
            panic!("{name}: {thumbnail:?}");
        };
        assert!(file.starts_with(root.join("cache")));
        assert_shows(&image::open(file).unwrap().into_rgba8(), size, places);
    }
    let cut = &tab.items_opt().unwrap()[index(&tab, "cut.heic")].thumbnail_opt;
    assert!(matches!(cut, Some(ItemThumbnail::NotImage)), "{cut:?}");

    // The gallery decodes the photo, as the toolkit would turn it once more
    select(&mut tab, "portrait.heic");
    let commands = tab.update(tab::Message::GalleryToggle, Modifiers::empty());
    let picture = decode(&runtime, commands).expect("the gallery decodes nothing");
    assert_shows(&picture, (120, 160), &PORTRAIT);

    // The other keys that move the gallery, which are not its own
    for (from, key, size, places) in [
        (
            "portrait.heic",
            tab::Message::SelectFirst,
            (240, 120),
            &LANDSCAPE[..],
        ),
        (
            "landscape.heif",
            tab::Message::SelectLast,
            (120, 160),
            &PORTRAIT[..],
        ),
        (
            "portrait.heic",
            tab::Message::ItemPageUp,
            (240, 120),
            &LANDSCAPE[..],
        ),
        (
            "landscape.heif",
            tab::Message::ItemPageDown,
            (120, 160),
            &PORTRAIT[..],
        ),
    ] {
        let mut tab = photo_tab(&whole);
        // One photo in each row, for the page keys
        tab.config.view = tab::View::List;
        load_thumbnails(&runtime, &mut tab);
        select(&mut tab, from);
        tab.update(tab::Message::GalleryToggle, Modifiers::empty());
        let commands = tab.update(key, Modifiers::empty());
        let picture = decode(&runtime, commands).expect("the gallery decodes nothing");
        assert_shows(&picture, size, places);
    }

    // The gallery opens on a photo, then steps to one, before their thumbnails are there
    let mut tab = photo_tab(&whole);
    draw(&tab);
    select(&mut tab, "landscape.heif");
    for (message, name, size, places) in [
        (
            tab::Message::GalleryToggle,
            "landscape.heif",
            (240, 120),
            &LANDSCAPE[..],
        ),
        (
            tab::Message::GalleryNext,
            "portrait.heic",
            (120, 160),
            &PORTRAIT[..],
        ),
    ] {
        let commands = tab.update(message, Modifiers::empty());
        assert!(decode(&runtime, commands).is_none());
        let path = whole.join(name);
        assert!(tab.shows_in_gallery(&path));
        let mut subscriptions = Subscriptions::new();
        let commands = loop {
            subscriptions.track(tab.subscription());
            let message = next_message(&runtime, &mut subscriptions);
            // The other photo's thumbnail is dropped, so that it still lacks one when stepped to
            if matches!(&message, tab::Message::Thumbnail(shown, _) if *shown == path) {
                break tab.update(message, Modifiers::empty());
            }
        };
        let picture = decode(&runtime, commands).expect("the gallery decodes nothing");
        assert_shows(&picture, size, places);
    }
}

/// Checks that `picture` is `badge.avif`, which may be scaled, with its transparency.
fn assert_shows_badge(picture: &RgbaImage) {
    let (width, height) = picture.dimensions();
    assert_eq!(width, height * 2, "{width}x{height}");
    for (place, (x, y), color) in BADGE {
        let pixel = picture.get_pixel(x * width / 160, y * height / 80).0;
        let same = if color[3] == 0 {
            pixel[3] == 0
        } else {
            pixel.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 12)
        };
        assert!(same, "{place}: {pixel:?} instead of {color:?}");
    }
}

/// The successful thumbnails below `cache`, with what changes when one is written anew.
fn cached_thumbnails(cache: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut found: Vec<_> = walkdir::WalkDir::new(cache)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| !entry.path().starts_with(cache.join("thumbnails/fail")))
        .map(|entry| {
            let metadata = entry.metadata().unwrap();
            let modified = metadata.modified().unwrap();
            (entry.into_path(), metadata.ino(), modified)
        })
        .collect();
    found.sort();
    found
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn avif_images_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    // As the app does when it starts
    heifer::image_crate::register_image_decoder_hooks();
    let dir = root.join("pictures");
    fs::create_dir(&dir).unwrap();
    let portrait = include_bytes!("../../samples/photo/portrait.avif");
    let badge = include_bytes!("../../samples/photo/badge.avif");
    for (name, content) in [
        ("badge.avif", &badge[..]),
        ("cut.avif", &portrait[..portrait.len() * 3 / 4]),
        ("portrait.avif", portrait),
    ] {
        fs::write(dir.join(name), content).unwrap();
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let cache = root.join("cache");
    let show = |picture: &str| {
        let mut tab = photo_tab(&dir);
        load_thumbnails(&runtime, &mut tab);
        if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            let path = PathBuf::from(artifacts).join(picture);
            draw(&tab).matches_image(path).unwrap();
        }
        let thumbnail = |name| &tab.items_opt().unwrap()[index(&tab, name)].thumbnail_opt;
        let read = |name| match thumbnail(name) {
            Some(ItemThumbnail::Image(widget::image::Handle::Path(_, file), _)) => {
                assert!(file.starts_with(&cache));
                image::open(file).unwrap().into_rgba8()
            }
            other => panic!("{name}: {other:?}"),
        };
        assert_shows(&read("portrait.avif"), (120, 160), &PORTRAIT);
        assert_shows_badge(&read("badge.avif"));
        let cut = thumbnail("cut.avif");
        assert!(matches!(cut, Some(ItemThumbnail::NotImage)), "{cut:?}");
        tab
    };

    show("avif-folder.png");
    let cached = cached_thumbnails(&cache);
    assert_eq!(cached.len(), 2, "{cached:?}");
    let mut tab = show("avif-folder-reopened.png");
    assert_eq!(cached_thumbnails(&cache), cached);

    select(&mut tab, "badge.avif");
    let commands = tab.update(tab::Message::GalleryToggle, Modifiers::empty());
    assert_shows_badge(&decode(&runtime, commands).expect("the gallery decodes nothing"));
}
