//! A thumbnail helper that stalls is stopped, and the files waiting for its worker get theirs.
//! A thumbnail that is still being made keeps its worker, also when nobody waits for it.

use super::*;
use crate::config::ThumbCfg;
use crate::item::{ItemThumbnail, TEST_HELPER_TIMEOUT};
use crate::tab::tests::Subscriptions;
use std::process::Command;
use std::time::{Duration, Instant};

/// Tells the child process its scratch folder.
const ROOT_VAR: &str = "ASTROFARER_THUMBNAIL_TIMEOUT_ROOT";
const DEADLINE: Duration = Duration::from_secs(1);
const FRAME: [u8; 4] = [30, 160, 60, 255];
/// As many as the workers, so that the image after them has to wait.
const STALLED: [&str; 4] = ["a1.stall", "a2.stall", "a3.stall", "a4.stall"];

#[test]
fn stalled_helpers_are_stopped_and_other_files_get_thumbnails() {
    run_in_a_process_of_its_own("stalled_folder_in_a_process_of_its_own");
}

#[test]
fn opening_a_folder_again_and_again_makes_no_more_thumbnails_at_once() {
    run_in_a_process_of_its_own("reopened_folder_in_a_process_of_its_own");
}

#[test]
fn thumbnails_stay_and_are_not_started_again_while_files_arrive() {
    run_in_a_process_of_its_own("changing_folder_in_a_process_of_its_own");
}

#[test]
fn a_stuck_device_does_not_hold_up_thumbnails_on_another() {
    run_in_a_process_of_its_own("stuck_device_in_a_process_of_its_own");
}

/// Runs the ignored `test` in a child process with helpers and a type database made for it.
fn run_in_a_process_of_its_own(test: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let system = path.join("system");
    let user = path.join("data");
    fs::create_dir_all(system.join("mime")).unwrap();
    std::os::unix::fs::symlink("/usr/share/icons", system.join("icons")).unwrap();
    fs::write(
        system.join("mime/globs2"),
        "50:application/x-stall:*.stall\n50:application/x-rescue:*.rescue\n50:image/png:*.png\n",
    )
    .unwrap();

    // A wrapper script that leaves partial output and waits for a program that never ends
    let stall = path.join("stall.sh");
    fs::write(
        &stall,
        "echo partial > \"$1\"\nsleep 60 &\necho \"$$ $!\" >> \"$2/pids\"\nwait\n",
    )
    .unwrap();
    image::RgbaImage::from_pixel(32, 32, image::Rgba(FRAME))
        .save(path.join("frame.png"))
        .unwrap();
    let stalling = format!("/bin/sh {} %o {}", stall.display(), path.display());
    let working = format!("cp {} %o", path.join("frame.png").display());
    // The user's helpers come before the system's
    for (data_dir, name, exec, types) in [
        (
            &user,
            "stall",
            &stalling,
            "application/x-stall;application/x-rescue;",
        ),
        (&system, "rescue", &working, "application/x-rescue;"),
    ] {
        fs::create_dir_all(data_dir.join("thumbnailers")).unwrap();
        fs::write(
            data_dir.join(format!("thumbnailers/{name}.thumbnailer")),
            format!("[Thumbnailer Entry]\nExec={exec}\nMimeType={types}\n"),
        )
        .unwrap();
    }

    // Helpers and types are read once per process
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg(format!("app::thumbnail_timeout_tests::{test}"))
        .env(ROOT_VAR, path)
        .env("XDG_CACHE_HOME", path.join("cache"))
        .env("XDG_DATA_HOME", user)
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

/// Whether the process is still running or waits to be reaped.
fn exists(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
}

fn files_below(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_below(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

fn grid_of(dir: PathBuf) -> Tab {
    let mut tab = Tab::new(
        Location::Path(dir),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.config.view = tab::View::Grid;
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    tab
}

/// Draws the grid, which tells the tab the items that want a thumbnail.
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

/// The processes of the stalling helper that were started, also those that ended.
fn helpers(root: &Path) -> Vec<String> {
    let pids = fs::read_to_string(root.join("pids")).unwrap_or_default();
    let pairs = pids.lines().filter_map(|line| line.split_once(' '));
    pairs.map(|(helper, _)| helper.to_owned()).collect()
}

fn workers() -> usize {
    std::thread::available_parallelism().unwrap().get().min(4)
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn reopened_folder_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    TEST_HELPER_TIMEOUT.set(Duration::from_secs(5)).unwrap();
    let dir = root.join("folder");
    fs::create_dir(&dir).unwrap();
    for name in STALLED {
        fs::write(dir.join(name), "content").unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut subscriptions = Subscriptions::new();

    let running = || helpers(&root).iter().filter(|pid| exists(pid)).count();
    let mut most = 0;
    for _ in 0..6 {
        let tab = grid_of(dir.clone());
        draw(&tab);
        subscriptions.track(tab.subscription());
        let start = Instant::now();
        while most < workers() && start.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(10));
            most = most.max(running());
        }
        std::thread::sleep(Duration::from_millis(200));
        most = most.max(running());
        // Leaving the folder
        subscriptions.track(cosmic::iced::Subscription::none());
    }
    assert_eq!(most, workers());
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn changing_folder_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    TEST_HELPER_TIMEOUT.set(Duration::from_secs(5)).unwrap();
    let dir = root.join("folder");
    fs::create_dir(&dir).unwrap();
    let image = dir.join("b.png");
    fs::write(dir.join(STALLED[0]), "content").unwrap();
    fs::copy(root.join("frame.png"), &image).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut tab = grid_of(dir.clone());
    let mut subscriptions = Subscriptions::new();
    let shown = |tab: &Tab| {
        let items = tab.items_opt().unwrap();
        let item = items.iter().find(|item| item.name == "b.png").unwrap();
        matches!(item.thumbnail_opt, Some(ItemThumbnail::Image(..)))
    };

    draw(&tab);
    subscriptions.track(tab.subscription());
    while !shown(&tab) || helpers(&root).is_empty() {
        let message = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(100), subscriptions.messages.recv()).await
        });
        if let Ok(message) = message {
            tab.update(message.unwrap(), Modifiers::empty());
        }
    }
    for file in 0..10 {
        // Before the others, so that every item moves
        fs::write(dir.join(format!("0{file}.txt")), "content").unwrap();
        tab.set_items(tab.location.scan(IconSizes::default()).1);
        assert!(shown(&tab), "file {file} took the thumbnail away");
        subscriptions.track(tab.subscription());
        draw(&tab);
        subscriptions.track(tab.subscription());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(helpers(&root).len(), 1, "the unfinished one started again");

    image::RgbaImage::from_pixel(64, 64, image::Rgba([200, 0, 0, 255]))
        .save(&image)
        .unwrap();
    tab.set_items(tab.location.scan(IconSizes::default()).1);
    assert!(!shown(&tab), "a changed image keeps its old thumbnail");
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn stuck_device_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    TEST_HELPER_TIMEOUT.set(Duration::from_secs(5)).unwrap();
    let stuck = tempfile::tempdir_in("/dev/shm").unwrap();
    let healthy = root.join("healthy");
    fs::create_dir(&healthy).unwrap();
    let device = |dir: &Path| std::os::unix::fs::MetadataExt::dev(&fs::metadata(dir).unwrap());
    assert_ne!(device(stuck.path()), device(&healthy));
    for name in STALLED {
        fs::write(stuck.path().join(name), "content").unwrap();
    }
    fs::copy(root.join("frame.png"), healthy.join("b.png")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();

    let tab = grid_of(stuck.path().to_owned());
    draw(&tab);
    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());
    let start = Instant::now();
    while helpers(&root).len() < workers() {
        assert!(start.elapsed() < Duration::from_secs(4), "no helper");
        std::thread::sleep(Duration::from_millis(10));
    }

    let tab = grid_of(healthy);
    draw(&tab);
    subscriptions.track(tab.subscription());
    let message = runtime.block_on(subscriptions.messages.recv()).unwrap();
    let tab::Message::Thumbnail(path, _) = message else {
        panic!("{message:?}");
    };
    assert_eq!(path.file_name().unwrap(), "b.png");
    assert!(
        helpers(&root).iter().all(|pid| exists(pid)),
        "the image waited for the other device"
    );
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn stalled_folder_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    TEST_HELPER_TIMEOUT.set(DEADLINE).unwrap();
    let dir = root.join("folder");
    fs::create_dir(&dir).unwrap();
    for name in STALLED.iter().chain(&["c.rescue"]) {
        fs::write(dir.join(name), "content").unwrap();
    }
    fs::copy(root.join("frame.png"), dir.join("b.png")).unwrap();

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut tab = grid_of(dir);

    let start = Instant::now();
    let mut subscriptions = Subscriptions::new();
    let mut arrived = Vec::new();
    let snapshot = loop {
        let snapshot = draw(&tab);
        subscriptions.track(tab.subscription());
        let items = tab.items_opt().unwrap();
        if items.iter().all(|item| item.thumbnail_opt.is_some()) {
            break snapshot;
        }
        let message = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(20), subscriptions.messages.recv()).await
        });
        let message = message.expect("a thumbnail never came").unwrap();
        if let tab::Message::Thumbnail(path, _) = &message {
            arrived.push((path.file_name().unwrap().to_owned(), start.elapsed()));
        }
        tab.update(message, Modifiers::empty());
    };
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let path = PathBuf::from(artifacts).join("stalled-folder.png");
        snapshot.matches_image(path).unwrap();
    }

    // The image got its thumbnail only once a stalled helper gave up its worker
    let (_, image_after) = arrived.iter().find(|(name, _)| name == "b.png").unwrap();
    assert!(*image_after >= DEADLINE, "{arrived:?}");

    let items = tab.items_opt().unwrap();
    let thumbnail = |name: &str| {
        let item = items.iter().find(|item| item.name == name).unwrap();
        item.thumbnail_opt.as_ref().unwrap()
    };
    for name in STALLED {
        assert!(matches!(thumbnail(name), ItemThumbnail::NotImage), "{name}");
    }
    assert!(matches!(thumbnail("b.png"), ItemThumbnail::Image(..)));
    match thumbnail("c.rescue") {
        ItemThumbnail::Image(widget::image::Handle::Rgba { pixels, .. }, _) => {
            assert_eq!(pixels[..4], FRAME);
        }
        other => panic!("{other:?}"),
    }

    let pids = fs::read_to_string(root.join("pids")).unwrap();
    assert_eq!(pids.lines().count(), STALLED.len() + 1, "{pids}");
    for line in pids.lines() {
        let (helper, child) = line.split_once(' ').unwrap();
        assert!(!exists(helper), "helper {helper} is not reaped");
        // The helper's own child is reaped by whoever adopted it, not by the app
        let gone_by = Instant::now() + Duration::from_secs(5);
        while exists(child) {
            assert!(Instant::now() < gone_by, "process {child} still runs");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let leftovers: Vec<_> = files_below(&root.join("cache/thumbnails"))
        .into_iter()
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("astrofarer-")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
