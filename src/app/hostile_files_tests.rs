//! A folder with files made to block or flood whoever reads them opens like any other.

use super::*;
use crate::config::IconSizes;
use crate::config::ThumbCfg;
use crate::item::ItemThumbnail;
use crate::mime_icon::mime_icon;
use crate::tab::tests::Subscriptions;
use flate2::{Compression, write::GzEncoder};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::process::Command;

/// The most memory the process may ever take to list and draw the folder.
const MAX_MEMORY_MB: u64 = 512;
/// Within this the whole test is over, or something in it blocks.
const DEADLINE: Duration = Duration::from_secs(300);
/// Tells the child process its scratch folder.
const ROOT_VAR: &str = "ASTROFARER_HOSTILE_FILES_ROOT";

#[test]
fn a_folder_with_hostile_files_shows_its_other_items() {
    let root = tempfile::tempdir().unwrap();
    let output = fs::File::create(root.path().join("output")).unwrap();
    // File types and icons, without the thumbnail helpers of this machine
    let system = root.path().join("system");
    fs::create_dir_all(system.join("mime")).unwrap();
    let types = "50:image/svg+xml:*.svg\n50:image/png:*.png\n50:image/jpeg:*.jpg\n\
                 50:text/plain:*.txt\n50:application/x-desktop:*.desktop\n\
                 50:image/x-xbitmap:*.xbm\n";
    fs::write(system.join("mime/globs2"), types).unwrap();
    symlink("/usr/share/icons", system.join("icons")).unwrap();
    // A process of its own, as a blocked thread cannot be stopped and memory is counted by process
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg("app::hostile_files_tests::hostile_folder_in_a_process_of_its_own")
        .env(ROOT_VAR, root.path())
        .env("RUST_LOG", "astrofarer=warn")
        .env("XDG_CACHE_HOME", root.path().join("cache"))
        .env("XDG_DATA_HOME", root.path().join("data"))
        .env("XDG_DATA_DIRS", system)
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if start.elapsed() > DEADLINE {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let output = fs::read_to_string(root.path().join("output")).unwrap();
    assert!(
        status.is_some_and(|status| status.success()) && output.contains("1 passed"),
        "{status:?}:\n{output}"
    );
    eprintln!("{output}");
}

fn memory_mb(field: &str) -> u64 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with(field)).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        / 1024
}

fn pipe(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
}

fn launcher(name: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName={name}\nIcon=/dev/zero\nExec=true\n")
}

const DRAWING: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='64' height='64'>\
                       <circle cx='32' cy='32' r='30' fill='orange'/></svg>";

/// Fills `dir` with hostile files, and with ordinary ones between them.
fn fill(dir: &Path) {
    let write = |name: &str, data: &str| fs::write(dir.join(name), data).unwrap();
    symlink("/dev/zero", dir.join("picture.svg")).unwrap();
    write(
        "refers.svg",
        "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
         width='64' height='64'><rect width='64' height='64' fill='teal'/>\
         <image width='9' height='9' xlink:href='/dev/zero'/>\
         <image width='9' height='9' xlink:href='/dev/ptmx'/></svg>",
    );
    let bomb = fs::File::create(dir.join("bomb.svg")).unwrap();
    let mut encoder = GzEncoder::new(io::BufWriter::new(bomb), Compression::default());
    let (start, end) = DRAWING.split_at(DRAWING.len() - "</svg>".len());
    let spaces = io::repeat(b' ').take(1_000_000_000);
    io::copy(
        &mut start.as_bytes().chain(spaces).chain(end.as_bytes()),
        &mut encoder,
    )
    .unwrap();
    encoder.finish().unwrap();
    assert!(fs::metadata(dir.join("bomb.svg")).unwrap().len() < 8_000_000);
    let comment = fs::File::create(dir.join("comment.svg")).unwrap();
    let mut encoder = GzEncoder::new(comment, Compression::default());
    let declarations = "<!ENTITY".repeat(1_900_000);
    write!(encoder, "{start}<!--{declarations}-->{end}").unwrap();
    encoder.finish().unwrap();
    pipe(&dir.join("pipe.png"));
    pipe(&dir.join("pipe.xbm"));
    symlink("/dev/zero", dir.join("device.xbm")).unwrap();
    symlink("/dev/zero", dir.join("device.jpg")).unwrap();
    // A regular file without an end
    symlink("/proc/self/pagemap", dir.join("endless.jpg")).unwrap();
    symlink("/proc/self/pagemap", dir.join(".hidden")).unwrap();
    symlink("/dev/zero", dir.join("device.desktop")).unwrap();
    pipe(&dir.join("pipe.desktop"));
    let padding = "#".repeat(1_000_000);
    write(
        "large.desktop",
        &format!("{}{padding}", launcher("Too large")),
    );

    write("drawing.svg", DRAWING);
    write("notes.txt", "Notes");
    let bits = "0xff, 0x01, ".repeat(16);
    write(
        "bitmap.xbm",
        &format!(
            "#define b_width 16\n#define b_height 16\nstatic unsigned char b_bits[] = {{{bits}}};\n"
        ),
    );
    write("tool.desktop", &launcher("Tool"));
    image::RgbImage::from_pixel(320, 200, image::Rgb([230, 200, 40]))
        .save(dir.join("photo.png"))
        .unwrap();
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn hostile_folder_in_a_process_of_its_own() {
    use rustix::process::{Resource, Rlimit, setrlimit};

    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    // As the toolkit does when the app starts
    image_extras::register();
    // Launchers present themselves only in such a folder
    let dir = root.join("data/applications");
    fs::create_dir_all(&dir).unwrap();
    fill(&dir);
    // A mistake must not take this machine's memory
    let limit = Some((memory_mb("VmSize") + 8 * MAX_MEMORY_MB) * 1024 * 1024);
    let limit = Rlimit {
        current: limit,
        maximum: limit,
    };
    setrlimit(Resource::As, limit).unwrap();

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut tab = Tab::new(
        Location::Path(dir.clone()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.config.view = tab::View::Grid;
    tab.set_items(tab.location.scan(IconSizes::default()).1);

    let mut subscriptions = Subscriptions::new();
    let mut longest = Duration::ZERO;
    loop {
        let start = Instant::now();
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut window = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(900.0, 700.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        // Draws the thumbnails, which is where the toolkit parses them
        let shown = window.snapshot(&cosmic::Theme::dark()).unwrap();
        drop(window);
        longest = longest.max(start.elapsed());

        subscriptions.track(tab.subscription());
        if tab
            .items_opt()
            .unwrap()
            .iter()
            .all(|item| item.hidden || item.metadata.is_dir() || item.thumbnail_opt.is_some())
        {
            if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
                let path = PathBuf::from(artifacts).join("hostile-folder.png");
                shown.matches_image(path).unwrap();
            }
            break;
        }
        let message = runtime.block_on(async {
            tokio::time::timeout(DEADLINE, subscriptions.messages.recv()).await
        });
        let message = message.expect("a thumbnail never came").unwrap();
        tab.update(message, Modifiers::empty());
    }
    eprintln!(
        "longest pause {longest:?}, memory {} MB",
        memory_mb("VmHWM")
    );
    assert!(memory_mb("VmHWM") < MAX_MEMORY_MB);

    let item = |name: &str| {
        let mut items = tab.items_opt().unwrap().iter();
        items.find(|item| item.name == name).unwrap()
    };
    let svg = |name: &str| match &item(name).thumbnail_opt {
        Some(ItemThumbnail::Svg(handle)) => format!("{handle:?}"),
        other => panic!("{name} ({}): {other:?}", item(name).mime),
    };
    let handle = widget::svg::Handle::from_memory(DRAWING.as_bytes());
    assert_eq!(svg("drawing.svg"), format!("{handle:?}"));
    svg("refers.svg");
    svg("comment.svg");
    for name in ["photo.png", "bitmap.xbm"] {
        let thumbnail = &item(name).thumbnail_opt;
        assert!(
            matches!(thumbnail, Some(ItemThumbnail::Image(..))),
            "{name}"
        );
    }
    let thumbnail = &item("notes.txt").thumbnail_opt;
    assert!(matches!(thumbnail, Some(ItemThumbnail::Text(_))));
    for name in [
        "picture.svg",
        "bomb.svg",
        "pipe.png",
        "pipe.xbm",
        "device.jpg",
        "device.xbm",
        "endless.jpg",
    ] {
        let thumbnail = &item(name).thumbnail_opt;
        assert!(
            matches!(thumbnail, Some(ItemThumbnail::NotImage)),
            "{name}: {thumbnail:?}"
        );
    }

    if cfg!(feature = "desktop") {
        assert_eq!(item("tool.desktop").display_name, "Tool");
    }
    for name in ["device.desktop", "pipe.desktop", "large.desktop"] {
        let item = item(name);
        assert_eq!(item.display_name, Item::display_name(name));
        let normal = mime_icon(item.mime.clone(), IconSizes::default().grid());
        assert_eq!(
            format!("{:?}", item.icon_handle_grid),
            format!("{normal:?}"),
            "{name}"
        );
    }
}

#[test]
fn a_hidden_list_counts_only_up_to_its_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["shown", "listed"] {
        fs::write(dir.path().join(name), name).unwrap();
    }
    let hidden = |list: &str| {
        fs::write(dir.path().join(".hidden"), list).unwrap();
        let items = crate::scan::scan_path(&dir.path().to_path_buf(), IconSizes::default());
        let names = items.into_iter().filter(|item| item.hidden);
        names.map(|item| item.name).collect::<HashSet<_>>()
    };
    let both = HashSet::from([".hidden".to_string(), "listed".to_string()]);
    assert_eq!(hidden("\n listed \nother\n"), both);
    let list = format!("listed\n{}", "x".repeat(1_000_000 - 7));
    assert_eq!(hidden(&list), both);
    let alone = HashSet::from([".hidden".to_string()]);
    assert_eq!(hidden(&format!("{list}x")), alone);
}
