//! A thumbnail helper that stalls is stopped, and the files waiting for its worker get theirs.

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
        .arg("app::thumbnail_timeout_tests::stalled_folder_in_a_process_of_its_own")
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

    let start = Instant::now();
    let mut subscriptions = Subscriptions::new();
    let mut arrived = Vec::new();
    let snapshot = loop {
        // Drawing the grid tells the tab which items want a thumbnail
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
        let snapshot = window.snapshot(&cosmic::Theme::dark()).unwrap();
        drop(window);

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
