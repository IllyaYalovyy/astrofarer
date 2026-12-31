//! A thumbnail helper that stalls is stopped, and the files waiting for its worker get theirs.
//! A thumbnail that is still being made keeps its worker, also when nobody waits for it.
//! A helper that ran out of time is not held against the file for good.

use super::*;
use crate::config::IconSizes;
use crate::config::ThumbCfg;
use crate::item::{ItemThumbnail, TEST_HELPER_TIMEOUT};
use crate::tab::tests::Subscriptions;
use crate::thumbnail_cacher::{CachedThumbnail, ThumbnailCacher, ThumbnailSize};
use cosmic::iced::futures::StreamExt;
use notify_debouncer_full::notify::event::{CreateKind, DataChange, EventKind, ModifyKind};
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

#[test]
fn a_timed_out_file_is_tried_again_when_its_folder_is_listed_anew() {
    run_in_a_process_of_its_own("timed_out_file_in_a_process_of_its_own");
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
        "50:video/x-stall:*.stall\n50:application/x-rescue:*.rescue\n50:application/x-fail:*.fail\n50:image/png:*.png\n",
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
            "video/x-stall;application/x-rescue;",
        ),
        (&system, "rescue", &working, "application/x-rescue;"),
        (&system, "fail", &"false %o".into(), "application/x-fail;"),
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

/// A window on the folder of a test, worked like its user and its watcher do.
struct Window {
    app: App,
    runtime: tokio::runtime::Runtime,
    subscriptions: Subscriptions,
    dir: PathBuf,
}

impl Window {
    fn new(dir: PathBuf) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let guard = runtime.enter();
        let app = super::compress_dialog_tests::app_in(&dir);
        let subscriptions = Subscriptions::new();
        drop(guard);
        let mut window = Self {
            app,
            runtime,
            subscriptions,
            dir,
        };
        window.reload();
        window
    }

    fn tab(&mut self) -> &mut Tab {
        let entity = self.app.tab_model.active();
        self.app.tab_model.data_mut::<Tab>(entity).unwrap()
    }

    /// Delivers the folder scan that `task` starts, if it starts one.
    fn deliver(&mut self, task: Task<Message>) {
        let _runtime = self.runtime.enter();
        let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
            return;
        };
        let scan = self.runtime.block_on(async {
            while let Some(action) = actions.next().await {
                if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                    message @ Message::TabRescan(..),
                )) = action
                {
                    return Some(message);
                }
            }
            None
        });
        if let Some(scan) = scan {
            let _ = self.app.update(scan);
        }
    }

    fn update(&mut self, message: Message) {
        let _runtime = self.runtime.enter();
        let task = self.app.update(message);
        drop(_runtime);
        self.deliver(task);
    }

    fn reload(&mut self) {
        self.update(Message::TabMessage(None, tab::Message::Reload));
    }

    fn search(&mut self, term: Option<&str>) {
        let _runtime = self.runtime.enter();
        let task = self.app.search_set_active(term.map(str::to_owned));
        drop(_runtime);
        self.deliver(task);
    }

    /// Writes `name` in the folder and tells the app as the watcher does.
    fn write(&mut self, name: &str, content: &str, kind: EventKind) {
        let path = self.dir.join(name);
        fs::write(&path, content).unwrap();
        let event = notify::Event::new(kind).add_path(path);
        self.update(Message::NotifyEvents(vec![DebouncedEvent::new(
            event,
            Instant::now(),
        )]));
    }

    /// A new file arrives, which lists the folder or runs the search again.
    fn arrive(&mut self, name: &str) {
        self.write(name, "content", EventKind::Create(CreateKind::File));
    }

    /// Draws the grid and starts the work that it then asks for.
    fn show(&mut self) {
        let _runtime = self.runtime.enter();
        let tab = self.tab();
        tab.config.view = tab::View::Grid;
        draw(tab);
        let subscription = self.tab().subscription();
        self.subscriptions.track(subscription);
    }

    /// Rows that are out of view ask for nothing.
    fn scroll_away(&mut self) {
        let _runtime = self.runtime.enter();
        self.subscriptions.track(cosmic::iced::Subscription::none());
    }

    /// Works until the stalling file is listed and no listed item waits for a thumbnail.
    fn settle(&mut self) {
        loop {
            self.show();
            let items = self.tab().items_opt().map_or(&[][..], |items| items);
            if items.iter().any(|item| item.name == "a.stall")
                && items.iter().all(|item| item.thumbnail_opt.is_some())
            {
                break;
            }
            let message = self.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(20), self.subscriptions.messages.recv())
                    .await
            });
            let message = message.expect("a thumbnail never came").unwrap();
            self.update(Message::TabMessage(None, message));
        }
    }

    /// Lists the items of `trash` in the Trash view, as after a change there.
    fn list_trash(&mut self, trash: &Path) {
        let items = fs::read_dir(trash.join("files"))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                let sizes = IconSizes::default();
                crate::trash::item_from_trash_child(
                    entry.path(),
                    entry.file_name(),
                    metadata,
                    sizes,
                )
                .unwrap()
            })
            .collect();
        self.tab().set_items(items);
    }
}

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn timed_out_file_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    TEST_HELPER_TIMEOUT.set(DEADLINE).unwrap();
    let dir = root.join("folder");
    fs::create_dir(&dir).unwrap();
    let slow = dir.join("a.stall");
    let broken = dir.join("b.fail");
    for path in [&slow, &broken] {
        fs::write(path, "content").unwrap();
    }
    let remembered = |path: &Path| {
        // Any size up to 128 pixels shares a cache
        let cacher = ThumbnailCacher::new(path, ThumbnailSize::from_pixel_size(128)).unwrap();
        matches!(cacher.get_cached_thumbnail(), CachedThumbnail::Failed)
    };
    let starts = || helpers(&root).len();
    let mut window = Window::new(dir.clone());

    // Scrolled away before the helper gives up, and back after it did
    window.show();
    let start = Instant::now();
    while helpers(&root).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "no helper");
        std::thread::sleep(Duration::from_millis(10));
    }
    window.scroll_away();
    while exists(&helpers(&root)[0]) {
        assert!(start.elapsed() < Duration::from_secs(10), "not stopped");
        std::thread::sleep(Duration::from_millis(10));
    }
    window.settle();
    assert_eq!(starts(), 1, "started again after scrolling back");
    assert!(remembered(&broken));
    assert!(!remembered(&slow));
    assert_eq!(files_below(&root.join("cache/thumbnails/fail")).len(), 1);

    window.arrive("c.txt");
    window.settle();
    assert_eq!(starts(), 1, "started again by a new file");

    // Written in place: the event for that lists nothing, the next file does
    let data = EventKind::Modify(ModifyKind::Data(DataChange::Any));
    window.write("a.stall", "the finished content", data);
    window.arrive("d.txt");
    window.settle();
    assert_eq!(starts(), 2, "a changed file was not tried again");

    window.search(Some("stall"));
    window.settle();
    assert_eq!(starts(), 3, "not tried in a search that was just started");
    window.arrive("e.txt");
    window.settle();
    window.search(Some("a.stall"));
    window.settle();
    assert_eq!(starts(), 3, "started again while the search stayed open");

    window.reload();
    window.settle();
    assert_eq!(starts(), 4, "not tried again after Reload of a search");
    window.search(None);
    window.settle();
    assert_eq!(starts(), 5, "not tried again in the folder opened anew");

    window.reload();
    window.settle();
    assert_eq!(starts(), 6, "not tried again after Reload");

    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    for location in [elsewhere, dir] {
        window
            .tab()
            .change_location(&Location::Path(location), None);
        window.scroll_away();
        window.reload();
    }
    window.settle();
    assert_eq!(starts(), 7, "not tried again on a later visit");
    assert!(!remembered(&slow));

    // XDG_DATA_HOME of this process
    let trash = root.join("data/Trash");
    for part in ["files", "info"] {
        fs::create_dir_all(trash.join(part)).unwrap();
    }
    let trashed = |name: &str| {
        fs::write(trash.join("files").join(name), "content").unwrap();
        let info = format!("[Trash Info]\nPath=/tmp/{name}\n");
        fs::write(trash.join(format!("info/{name}.trashinfo")), info).unwrap();
    };
    trashed("a.stall");
    window.tab().change_location(&Location::Trash, None);
    window.scroll_away();
    window.list_trash(&trash);
    window.settle();
    assert_eq!(starts(), 8, "not tried in Trash");
    trashed("f.txt");
    window.list_trash(&trash);
    window.settle();
    assert_eq!(starts(), 8, "started again when Trash changed");
}
