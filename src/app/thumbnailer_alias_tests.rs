//! A video gets its helper's frame whichever name of its type the helper registered.

use super::*;
use crate::config::IconSizes;
use crate::config::ThumbCfg;
use crate::item::ItemThumbnail;
use crate::tab::tests::Subscriptions;
use std::process::Command;

/// Tells the child process its scratch folder.
const ROOT_VAR: &str = "ASTROFARER_THUMBNAILER_ALIAS_ROOT";
/// Tells the child process the type that its MIME database gives an MKV file.
const TYPE_VAR: &str = "ASTROFARER_THUMBNAILER_ALIAS_TYPE";

const MKV_FRAME: [u8; 4] = [200, 30, 30, 255];
const WEBM_FRAME: [u8; 4] = [30, 30, 200, 255];

#[test]
fn a_helper_registered_under_the_alias_shows_the_video() {
    show_videos("video/matroska", "video/x-matroska;");
}

#[test]
fn a_helper_registered_under_the_canonical_name_shows_the_video() {
    show_videos("video/x-matroska", "video/matroska;");
}

#[test]
fn a_helper_registered_under_both_names_runs_once() {
    show_videos("video/matroska", "video/x-matroska;video/matroska;");
}

/// Opens the videos in a process of its own, as helpers and types are read once per process.
/// Its MIME database types an MKV file as `mkv_type`, and its MKV helper lists `registered`.
fn show_videos(mkv_type: &str, registered: &str) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let system = path.join("system");
    fs::create_dir_all(system.join("mime")).unwrap();
    fs::create_dir_all(system.join("thumbnailers")).unwrap();
    fs::write(
        system.join("mime/globs2"),
        format!("50:{mkv_type}:*.mkv\n50:video/webm:*.webm\n"),
    )
    .unwrap();
    fs::write(
        system.join("mime/aliases"),
        "video/x-matroska video/matroska\n",
    )
    .unwrap();

    // A helper logs each run, and has a frame for a file that says "clip"
    let script = path.join("helper.sh");
    fs::write(
        &script,
        "echo \"$1 ${2##*/}\" >> \"$4/runs\"\ngrep -q clip \"$2\" && cp \"$4/$1.png\" \"$3\"\n",
    )
    .unwrap();
    for (helper, types, frame) in [
        ("mkv", registered, MKV_FRAME),
        ("webm", "video/webm;", WEBM_FRAME),
    ] {
        image::RgbaImage::from_pixel(32, 18, image::Rgba(frame))
            .save(path.join(format!("{helper}.png")))
            .unwrap();
        fs::write(
            system.join(format!("thumbnailers/{helper}.thumbnailer")),
            format!(
                "[Thumbnailer Entry]\nExec=/bin/sh {} {helper} %i %o {}\nMimeType={types}\n",
                script.display(),
                path.display()
            ),
        )
        .unwrap();
    }

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg("app::thumbnailer_alias_tests::videos_in_a_process_of_its_own")
        .env(ROOT_VAR, path)
        .env(TYPE_VAR, mkv_type)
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

#[test_log::test]
#[ignore = "runs only in the child process that its parent test starts"]
fn videos_in_a_process_of_its_own() {
    let Some(root) = std::env::var_os(ROOT_VAR).map(PathBuf::from) else {
        return;
    };
    let dir = root.join("videos");
    fs::create_dir(&dir).unwrap();
    for (name, content) in [
        ("clip.mkv", "clip"),
        ("unreadable.mkv", "damaged"),
        ("clip.webm", "clip"),
    ] {
        fs::write(dir.join(name), content).unwrap();
    }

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

    let mut subscriptions = Subscriptions::new();
    loop {
        // Drawing the grid tells the tab which items want a thumbnail
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut window = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(600.0, 300.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        window.snapshot(&cosmic::Theme::dark()).unwrap();
        drop(window);

        subscriptions.track(tab.subscription());
        let items = tab.items_opt().unwrap();
        if items.iter().all(|item| item.thumbnail_opt.is_some()) {
            break;
        }
        let message = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(60), subscriptions.messages.recv()).await
        });
        let message = message.expect("a thumbnail never came").unwrap();
        tab.update(message, Modifiers::empty());
    }

    let mkv_type = std::env::var(TYPE_VAR).unwrap();
    let items = tab.items_opt().unwrap();
    let item = |name: &str| items.iter().find(|item| item.name == name).unwrap();
    let frame = |name: &str| match &item(name).thumbnail_opt {
        Some(ItemThumbnail::Image(widget::image::Handle::Rgba { pixels, .. }, _)) => {
            pixels[..4].to_vec()
        }
        other => panic!("{name}: {other:?}"),
    };
    assert_eq!(item("clip.mkv").mime.essence_str(), mkv_type);
    assert_eq!(frame("clip.mkv"), MKV_FRAME);
    assert_eq!(frame("clip.webm"), WEBM_FRAME);
    let unreadable = &item("unreadable.mkv").thumbnail_opt;
    assert!(
        matches!(unreadable, Some(ItemThumbnail::NotImage)),
        "{unreadable:?}"
    );

    let runs = fs::read_to_string(root.join("runs")).unwrap();
    let mut runs: Vec<&str> = runs.lines().collect();
    runs.sort_unstable();
    assert_eq!(
        runs,
        ["mkv clip.mkv", "mkv unreadable.mkv", "webm clip.webm"]
    );
}
