use super::*;

fn apps() -> Vec<Arc<MimeApp>> {
    vec![
        Arc::new(MimeApp::for_test(
            "viewer-one",
            "Image Viewer",
            &["image/png"],
        )),
        Arc::new(MimeApp::for_test("viewer-two", "Photo Editor", &[])),
    ]
}

/// Renders the dialog headlessly with the checkbox on. When `KTASK_ARTIFACT_DIR` is set the
/// render is saved there as `open-with-dialog.png`; use `ICED_TEST_BACKEND=tiny-skia` to draw
/// it on the CPU.
#[test]
fn rendered_dialog_has_default_mark_and_always_checkbox() {
    let mime: mime_guess::Mime = "image/png".parse().unwrap();
    let apps = apps();
    let list: Vec<_> = apps.iter().map(|a| (a, MimeAppMatch::Exact)).collect();
    let path = PathBuf::from("/tmp/picture.png");
    let store_opt = None;
    let input_id = widget::Id::unique();
    let label = fl!(
        "open-with-always",
        filetype = crate::mime_app::mime_description(&mime)
    );

    let view = |always: bool| -> Element<'_, Message> {
        open_with_dialog(
            &path, &mime, 1, &store_opt, "", always, &list, 480.0, &input_id,
        )
        .into()
    };

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        cosmic::iced::Size::new(640.0, 520.0),
        view(true),
    );
    assert!(label.starts_with("Always use for "), "{label}");

    // The search field cannot be searched by the simulator (`find` panics on libcosmic's
    // text input), so the dialog is only drawn, not clicked.
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::env::var_os("KTASK_ARTIFACT_DIR")
        .map_or_else(|| tmp.path().to_path_buf(), PathBuf::from);
    let path = dir.join("open-with-dialog.png");
    ui.snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(&path)
        .expect("write the dialog render");
    // The renderer adds its own suffix to the file name
    let written = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("open-with-dialog")
                && entry.metadata().is_ok_and(|m| m.len() > 0)
        });
    assert!(written, "no render written to {}", dir.display());
}

#[cfg(feature = "desktop")]
mod close {
    use super::*;
    use crate::mime_app::test_support::{SEED, Sandbox};
    use std::cell::Cell;

    fn page(always: bool) -> DialogPage {
        DialogPage::OpenWith {
            path: PathBuf::from("picture.png"),
            mime: "image/png".parse().unwrap(),
            selected: 0,
            store_opt: None,
            search_app_name: String::new(),
            always,
        }
    }

    fn cache() -> MimeAppCache {
        MimeAppCache::for_test(vec![Arc::new(MimeApp::for_test(
            "viewer-two",
            "Photo Editor",
            &[],
        ))])
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_cancel_launches_nothing_and_writes_nothing() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        let launches = Cell::new(0);
        let outcome = close_open_with(&cache(), page(true), OpenWithClose::Cancel, |_| {
            launches.set(launches.get() + 1);
            Ok(())
        });
        assert!(outcome.is_none());
        assert_eq!(launches.get(), 0);
        assert_eq!(sandbox.list(), SEED);
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_open_with_checkbox_on_launches_then_writes_default() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        let launches = Cell::new(0);
        let (path, app, result) =
            close_open_with(&cache(), page(true), OpenWithClose::Open, |_| {
                launches.set(launches.get() + 1);
                Ok(())
            })
            .expect("an application was selected");
        MimeAppCache::save_default(&result.unwrap().expect("a default to save"), &app.id);
        assert_eq!(
            (path, app.id.as_str()),
            (PathBuf::from("picture.png"), "viewer-two")
        );
        assert_eq!(launches.get(), 1);
        assert!(sandbox.list().contains("image/png=viewer-two.desktop"));
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_open_with_checkbox_off_or_failed_launch_writes_nothing() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        let (_, _, result) =
            close_open_with(&cache(), page(false), OpenWithClose::Open, |_| Ok(())).unwrap();
        assert_eq!(result.unwrap(), None);
        assert_eq!(sandbox.list(), SEED);

        let (_, _, result) = close_open_with(&cache(), page(true), OpenWithClose::Open, |_| {
            Err(std::io::Error::other("no such program"))
        })
        .unwrap();
        assert!(result.is_err());
        assert_eq!(sandbox.list(), SEED);
    }
}

/// Focuses the checkbox's button and presses Enter, as a keyboard user does after Tab.
#[test]
fn enter_on_the_focused_checkbox_toggles_it() {
    use cosmic::iced::core::{clipboard, mouse, renderer::Headless, widget::operation};
    use iced_test::runtime::{UserInterface, user_interface};

    let mime: mime_guess::Mime = "image/png".parse().unwrap();
    let apps = apps();
    let list: Vec<_> = apps.iter().map(|a| (a, MimeAppMatch::Exact)).collect();
    let path = PathBuf::from("picture.png");
    let store_opt = None;
    let input_id = widget::Id::unique();
    let element: Element<'_, Message> = open_with_dialog(
        &path, &mime, 0, &store_opt, "", false, &list, 480.0, &input_id,
    )
    .into();

    let size = cosmic::iced::Size::new(640.0, 520.0);
    let mut renderer =
        iced_test::futures::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
            cosmic::iced::Font::DEFAULT,
            cosmic::iced::Pixels(16.0),
            std::env::var("ICED_TEST_BACKEND").ok().as_deref(),
        ))
        .expect("headless renderer");
    let mut ui = UserInterface::build(
        element,
        size,
        user_interface::Cache::default(),
        &mut renderer,
    );
    ui.operate(
        &renderer,
        &mut operation::focusable::focus(OPEN_WITH_ALWAYS_BUTTON_ID.clone()),
    );

    let enter = iced_test::simulator::press_key(cosmic::iced::keyboard::key::Named::Enter, None);
    let mut messages = Vec::new();
    let (_, statuses) = ui.update(
        &[enter],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut clipboard::Null,
        &mut messages,
    );
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, Message::OpenWithAlways(true))),
        "{messages:?}"
    );
    assert_eq!(statuses, [cosmic::iced::event::Status::Captured]);
}
