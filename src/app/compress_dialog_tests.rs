use super::*;
use crate::config::IconSizes;
use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::mouse::Event as MouseEvent;
use cosmic::iced::{Event, Point, Size};
use std::io::Read;

/// The app showing `dir`, without a settings store. Needs an entered tokio runtime.
pub(super) fn app_in(dir: &Path) -> App {
    let (mut app, _) = App::init(
        Core::default(),
        Flags {
            config_handler: None,
            config: Config::default(),
            state_handler: None,
            state: State::default(),
            locations: vec![Location::Path(dir.to_path_buf())],
            uris: Vec::new(),
        },
    );
    let _ = app.answer();
    app
}

/// Selects only `name` in the active tab and asks to compress it.
fn compress(app: &mut App, dir: &Path, name: &str) {
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    let (_, items) = Location::Path(dir.to_path_buf()).scan(IconSizes::default());
    tab.set_items(items);
    for item in tab.items_opt.iter_mut().flatten() {
        item.state.selected = item.name == name;
    }
    let _ = app.update(Message::Compress(None));
}

fn suggested_name(app: &App) -> &str {
    let Some(DialogPage::Compress { name, .. }) = app.dialog_pages.front() else {
        panic!("no archive dialog");
    };
    name
}

#[test]
fn menu_actions_stop_folder_sizes_and_switch_them_to_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join("folder")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(tmp.path());
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    tab.set_items(
        Location::Path(tmp.path().to_path_buf())
            .scan(IconSizes::default())
            .1,
    );
    let mut perform = |action: Action| {
        let _ = app.update(action.message(None));
        let tab = app.tab_model.data::<Tab>(entity).unwrap();
        (tab.can_stop_folder_sizes(), tab.config.exact_sizes)
    };

    assert_eq!(perform(Action::CalculateAllFolderSizes), (true, false));
    assert_eq!(perform(Action::StopFolderSizes), (false, false));
    assert_eq!(perform(Action::ToggleExactSizes), (false, true));
    assert_eq!(perform(Action::ToggleExactSizes), (false, false));
}

#[test]
fn the_chosen_compression_level_reaches_the_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("notes.txt"), "text").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);

    for (archive_type, level) in [
        (ArchiveType::Zip, CompressionLevel::Fast),
        (ArchiveType::Tgz, CompressionLevel::High),
    ] {
        compress(&mut app, dir, "notes.txt");
        let mut page = app.dialog_pages.front().unwrap().clone();
        let DialogPage::Compress {
            archive_type: chosen_type,
            level: chosen_level,
            ..
        } = &mut page
        else {
            panic!("no archive dialog");
        };
        assert_eq!(*chosen_level, CompressionLevel::Normal);
        *chosen_type = archive_type;
        *chosen_level = level;
        let _ = app.update(Message::DialogUpdate(page));
        let id = app.pending_operation_id;
        let _queued = app.update_and_answer(Message::DialogComplete);
        let (operation, _controller) = app.pending_operations.remove(&id).unwrap();
        let Operation::Compress {
            archive_type: queued_type,
            level: queued_level,
            ..
        } = operation
        else {
            panic!("not a compression: {operation:?}");
        };
        assert_eq!((queued_type, queued_level), (archive_type, level));
    }
}

/// Threads on Linux whose name is `name`. Threads a thread starts take its name.
fn threads_named(name: &str) -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|task| fs::read_to_string(task.ok()?.path().join("comm")).ok())
        .filter(|comm| comm.trim_end() == name)
        .count()
}

#[test]
fn the_chosen_thread_limit_reaches_the_zstd_writer() {
    use crate::operation::reader::throttle::Throttle;
    const LABEL: &str = "Compression threads";
    const RUNNER: &str = "zst-limit-test";

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("data")).unwrap();
    let text = b"compressible line of text\n".repeat(4096);
    fs::write(dir.join("data/a.txt"), &text).unwrap();
    fs::write(dir.join("data/b.txt"), &text).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);

    // Only the zstd writer takes a limit
    for &archive_type in ArchiveType::all() {
        compress(&mut app, dir, "data");
        let mut page = app.dialog_pages.front().unwrap().clone();
        let DialogPage::Compress {
            archive_type: chosen,
            ..
        } = &mut page
        else {
            panic!("no archive dialog");
        };
        *chosen = archive_type;
        let _ = app.update(Message::DialogUpdate(page));
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            ARCHIVE_DIALOG,
            Application::dialog(&app).expect("the archive dialog is shown"),
        );
        let shown = label_bounds(&mut ui, LABEL).is_some();
        assert_eq!(
            shown,
            archive_type == ArchiveType::TarZst,
            "{archive_type:?}"
        );
        if shown && let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the dialog")
                .matches_image(PathBuf::from(artifacts).join("compress-zstd-threads.png"))
                .expect("write the dialog render");
        }
        drop(ui);
        let _ = app.update(Message::DialogCancel);
    }

    let mut workers = Vec::new();
    for count in [1, 3] {
        let archive = dir.join("data.tar.zst");
        let _ = fs::remove_file(&archive);
        compress(&mut app, dir, "data");
        let mut page = app.dialog_pages.front().unwrap().clone();
        let DialogPage::Compress {
            archive_type,
            threads,
            ..
        } = &mut page
        else {
            panic!("no archive dialog");
        };
        assert_eq!(*threads, CompressionThreads::default());
        *archive_type = ArchiveType::TarZst;
        *threads = CompressionThreads::new(count);
        let _ = app.update(Message::DialogUpdate(page));
        let id = app.pending_operation_id;
        let _queued = app.update_and_answer(Message::DialogComplete);
        let (operation, controller) = app.pending_operations.remove(&id).unwrap();
        let Operation::Compress { threads, .. } = &operation else {
            panic!("not a compression: {operation:?}");
        };
        assert_eq!(threads.get(), count);

        // Held once the first file is in, while the writer is still open. The threads of
        // the operation all take the name of the one running it.
        let held = Throttle::holding(&dir.join("data"), 1);
        let performed = std::thread::Builder::new()
            .name(RUNNER.into())
            .spawn({
                let controller = controller.clone();
                move || {
                    let (tx, _rx) = mpsc::channel(1);
                    compio::runtime::Runtime::new().unwrap().block_on(
                        operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller),
                    )
                }
            })
            .unwrap();
        let started = Instant::now();
        while controller.snapshot().bytes_done == 0 {
            assert!(!performed.is_finished(), "finished without being held");
            assert!(started.elapsed() < Duration::from_secs(30), "stuck");
            std::thread::sleep(Duration::from_millis(2));
        }
        workers.push(threads_named(RUNNER));
        drop(held);
        performed.join().unwrap().unwrap();

        crate::archive::verify(&archive, &None, &Controller::default()).unwrap();
        let decoder = zstd::stream::read::Decoder::new(fs::File::open(&archive).unwrap());
        let mut tar = tar::Archive::new(decoder.unwrap());
        let mut names = Vec::new();
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            names.push(entry.path().unwrap().to_string_lossy().into_owned());
            let mut contents = Vec::new();
            entry.read_to_end(&mut contents).unwrap();
            if entry.header().entry_type().is_file() {
                assert_eq!(contents, text);
            }
        }
        names.sort();
        assert_eq!(names, ["data", "data/a.txt", "data/b.txt"]);
    }
    // One thread compresses in the operation's own thread; three are zstd workers
    assert_eq!(workers[1], workers[0] + 3, "{workers:?}");
}

const ARCHIVE_DIALOG: Size = Size::new(640.0, 640.0);
const ZIP_PASSWORD: &str = "s3cret-pw";

/// Where the dialog shows `text` as a label. A plain text selector would ask the libcosmic
/// text inputs for their text, which they do not implement.
fn label_bounds(
    ui: &mut iced_test::Simulator<'_, Message, cosmic::Theme, cosmic::Renderer>,
    text: &str,
) -> Option<cosmic::iced::Rectangle> {
    ui.find(
        |candidate: iced_test::selector::Candidate<'_>| match candidate {
            iced_test::selector::Candidate::Text {
                bounds, content, ..
            } if content == text => Some(bounds),
            _ => None,
        },
    )
    .ok()
}

/// Presses Backspace `erase` times in the field below the label `label` of the "Create
/// archive" dialog, types `typed` and hands what that sends to the app.
fn type_below(app: &mut App, label: &str, erase: usize, typed: &str) {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        ARCHIVE_DIALOG,
        Application::dialog(app).expect("the archive dialog is shown"),
    );
    let label =
        label_bounds(&mut ui, label).unwrap_or_else(|| panic!("{label:?} is not in the dialog"));
    let field = Point::new(label.x + 20.0, label.y + label.height + 16.0);
    ui.point_at(field);
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved { position: field })]);
    let _ = ui.simulate(iced_test::simulator::click());
    // The click put the cursor where it landed
    let _ = ui.tap_key(iced_test::core::keyboard::key::Named::End);
    for _ in 0..erase {
        let _ = ui.tap_key(iced_test::core::keyboard::key::Named::Backspace);
    }
    if !typed.is_empty() {
        let _ = ui.typewrite(typed);
    }
    let messages: Vec<_> = ui.into_messages().collect();
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, Message::DialogUpdate(DialogPage::Compress { .. }))),
        "no update from the field below {label:?}: {messages:?}"
    );
    for message in messages {
        let _ = app.update(message);
    }
}

/// What clicking "Create" in the archive dialog sends, saving the dialog to
/// `KTASK_ARTIFACT_DIR` as `render` when set. Fails unless the dialog shows `shown`.
fn click_create(app: &App, shown: &[&str], render: &str) -> Vec<Message> {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        ARCHIVE_DIALOG,
        Application::dialog(app).expect("the archive dialog is shown"),
    );
    for text in shown {
        assert!(
            label_bounds(&mut ui, text).is_some(),
            "{text:?} is not shown"
        );
    }
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the dialog")
            .matches_image(PathBuf::from(artifacts).join(render))
            .expect("write the dialog render");
    }
    let create = label_bounds(&mut ui, "Create").expect("the Create button");
    ui.point_at(create.center());
    let _ = ui.simulate([Event::Mouse(MouseEvent::CursorMoved {
        position: create.center(),
    })]);
    let _ = ui.simulate(iced_test::simulator::click());
    ui.into_messages().collect()
}

#[test]
fn a_zip_password_must_be_confirmed_and_then_opens_the_archive() {
    const WRONG: &str = "s3cret-px";
    const METHOD: &str = "A password encrypts the files with AES-256. File and folder names \
                              stay readable without it.";
    const MISMATCH: &str = "The passwords do not match.";
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("notes.txt"), "private notes").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);
    compress(&mut app, dir, "notes.txt");
    let id = app.pending_operation_id;

    // The method is stated before anything is typed
    let _ = click_create(&app, &[METHOD], "compress-zip-encryption.png");

    type_below(&mut app, "Password", 0, ZIP_PASSWORD);
    type_below(&mut app, "Confirm password", 0, WRONG);
    let sent = click_create(&app, &[METHOD, MISMATCH], "compress-passwords-differ.png");
    assert!(
        !sent.iter().any(|m| matches!(m, Message::DialogComplete)),
        "{sent:?}"
    );
    // Enter in a field, or anything else completing the dialog, creates nothing either
    let _ = app.update(Message::DialogComplete);
    assert!(app.pending_operations.is_empty());
    assert_eq!(app.pending_operation_id, id);
    assert!(matches!(
        app.dialog_pages.front(),
        Some(DialogPage::Compress { .. })
    ));
    assert!(!dir.join("notes.zip").exists());

    // The last character is retyped
    type_below(&mut app, "Confirm password", 1, "w");
    let page = app.dialog_pages.front().unwrap();
    let DialogPage::Compress {
        password, confirm, ..
    } = page
    else {
        panic!("no archive dialog");
    };
    assert!(password == confirm && password.0 == ZIP_PASSWORD);
    assert!(!format!("{page:?}").contains(ZIP_PASSWORD));
    let message = Message::DialogUpdate(page.clone());
    assert!(!format!("{message:?}").contains(ZIP_PASSWORD));
    let sent = click_create(&app, &[METHOD], "compress-passwords-match.png");
    assert!(
        sent.iter().any(|m| matches!(m, Message::DialogComplete)),
        "{sent:?}"
    );
    // The unrun task owns the primary controller: dropping it would cancel the operation
    let _queued: Vec<_> = sent.into_iter().map(|m| app.update_and_answer(m)).collect();
    let (operation, controller) = app.pending_operations[&id].clone();
    assert!(!format!("{operation:?}").contains(ZIP_PASSWORD));
    let (tx, _rx) = mpsc::channel(1);
    compio::runtime::Runtime::new()
        .unwrap()
        .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
        .unwrap();

    let archive = dir.join("notes.zip");
    let mut zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
    // The name is listed without the password, as the dialog says
    let names: Vec<_> = zip
        .file_names()
        .map(|name| name.unwrap().into_owned())
        .collect();
    assert_eq!(names, ["notes.txt"]);
    assert!(
        zip.by_name("notes.txt").is_err(),
        "readable without a password"
    );
    assert!(zip.by_name_decrypt("notes.txt", WRONG.as_bytes()).is_err());
    let mut contents = String::new();
    let mut entry = zip
        .by_name_decrypt("notes.txt", ZIP_PASSWORD.as_bytes())
        .unwrap();
    assert!(entry.encrypted());
    entry.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "private notes");

    // The app's own extraction asks for the password, then opens the archive with it
    let out = tempfile::tempdir().unwrap();
    let error =
        crate::archive::extract(&archive, out.path(), out.path(), &None, &Default::default())
            .unwrap_err();
    assert!(
        matches!(error.kind, OperationErrorType::PasswordRequired),
        "{error:?}"
    );
    let unpacked = out.path().join("unpacked");
    fs::create_dir(&unpacked).unwrap();
    crate::archive::extract(
        &archive,
        &unpacked,
        out.path(),
        &Some(ZIP_PASSWORD.to_owned()),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(unpacked.join("notes.txt")).unwrap(),
        "private notes"
    );
}

#[test]
fn a_selected_folder_is_archived_under_its_whole_name() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("release-1.2/docs")).unwrap();
    fs::write(dir.join("release-1.2/docs/readme"), "read me").unwrap();
    fs::write(dir.join("notes.txt"), "not selected").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);

    // A file still loses its extension
    compress(&mut app, dir, "notes.txt");
    assert_eq!(suggested_name(&app), "notes");
    let _ = app.update(Message::DialogCancel);

    for &archive_type in ArchiveType::all() {
        compress(&mut app, dir, "release-1.2");
        assert_eq!(suggested_name(&app), "release-1.2");
        let mut page = app.dialog_pages.front().unwrap().clone();
        let DialogPage::Compress {
            archive_type: chosen,
            ..
        } = &mut page
        else {
            panic!("no archive dialog");
        };
        *chosen = archive_type;
        let _ = app.update(Message::DialogUpdate(page));
        if archive_type == ArchiveType::Zip {
            type_below(&mut app, "Password", 0, ZIP_PASSWORD);
            assert!(matches!(
                app.dialog_pages.front(),
                Some(DialogPage::Compress { password, .. }) if password.0 == ZIP_PASSWORD
            ));
            type_below(&mut app, "Password", ZIP_PASSWORD.len(), "");
        }
        let id = app.pending_operation_id;
        // The unrun task owns the primary controller: dropping it would cancel the operation
        let _queued = app.update_and_answer(Message::DialogComplete);
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, _rx) = mpsc::channel(1);
        compio::runtime::Runtime::new()
            .unwrap()
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
            .unwrap();

        let archive = dir.join(format!("release-1.2{}", archive_type.extension()));
        let file = fs::File::open(archive).unwrap();
        let mut names = Vec::new();
        let mut contents = String::new();
        match archive_type {
            ArchiveType::Zip => {
                let mut zip = zip::ZipArchive::new(file).unwrap();
                names.extend(zip.file_names().map(|name| name.unwrap().into_owned()));
                let mut entry = zip.by_name("release-1.2/docs/readme").unwrap();
                assert!(!entry.encrypted());
                entry.read_to_string(&mut contents).unwrap();
            }
            ArchiveType::Tgz | ArchiveType::TarZst => {
                let reader: Box<dyn Read> = if archive_type == ArchiveType::Tgz {
                    Box::new(flate2::read::GzDecoder::new(file))
                } else {
                    Box::new(zstd::stream::read::Decoder::new(file).unwrap())
                };
                let mut tar = tar::Archive::new(reader);
                for entry in tar.entries().unwrap() {
                    let mut entry = entry.unwrap();
                    let mut name = entry.path().unwrap().to_str().unwrap().to_string();
                    if entry.header().entry_type().is_dir() {
                        name.push('/');
                    } else {
                        entry.read_to_string(&mut contents).unwrap();
                    }
                    names.push(name);
                }
            }
        }
        names.sort();
        assert_eq!(
            names,
            [
                "release-1.2/",
                "release-1.2/docs/",
                "release-1.2/docs/readme"
            ]
        );
        assert_eq!(contents, "read me");
    }
}

#[test]
fn disconnect_while_compressing_is_shown_with_the_stage_and_leftover() {
    use crate::operation::destination::{Stage, fault::Disconnect};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("hello.txt"), "mine").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);
    let _storage = Disconnect::at(Stage::Write, dir);

    let body = fail_to_compress(
        &mut app,
        dir,
        &[dir.join("hello.txt")],
        "compress-disconnected.png",
    );

    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".part"))
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    let plain = body.replace(['\u{2068}', '\u{2069}'], "");
    assert_eq!(
        plain.lines().collect::<Vec<_>>(),
        [
            "Couldn't compress \"hello.txt\"".to_string(),
            format!(
                "Writing to \"{}\" failed: {}",
                dir.join("photos.zip").display(),
                std::io::Error::from_raw_os_error(libc::ENOTCONN)
            ),
            format!(
                "Temporary data couldn't be removed and may remain at \"{}\".",
                left[0].display()
            ),
        ]
    );
    assert_eq!(fs::read(dir.join("hello.txt")).unwrap(), b"mine");
    assert!(!dir.join("photos.zip").exists());
}

/// Confirms the "Create archive" dialog for `paths`, runs the queued operation and hands its
/// error back to the app, then draws the dialog the user is left with. Saved to
/// `KTASK_ARTIFACT_DIR` as `render` when set; use `ICED_TEST_BACKEND=tiny-skia`.
fn fail_to_compress(app: &mut App, dir: &Path, paths: &[PathBuf], render: &str) -> String {
    offer_to_compress(app, dir, paths);
    confirm_and_fail(app, render)
}

/// Opens the "Create archive" dialog with a name that nothing has.
fn offer_to_compress(app: &mut App, dir: &Path, paths: &[PathBuf]) {
    let _ = app.update_and_answer(Message::DialogPush(
        DialogPage::Compress {
            paths: paths.into(),
            to: dir.to_path_buf(),
            name: "photos".into(),
            archive_type: ArchiveType::Zip,
            level: CompressionLevel::default(),
            threads: CompressionThreads::default(),
            password: Password::default(),
            confirm: Password::default(),
        },
        None,
    ));
}

fn confirm_and_fail(app: &mut App, render: &str) -> String {
    let id = app.pending_operation_id;
    // The unrun task owns the primary controller: dropping it would cancel the operation
    let _queued = app.update(Message::DialogComplete);
    let (operation, controller) = app.pending_operations[&id].clone();

    let (tx, _rx) = mpsc::channel(1);
    let err = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
        .expect_err("the archive must not be created");
    let _ = app.update(Message::PendingError(id, err));

    let Some(DialogPage::FailedOperations(ids)) = app.dialog_pages.front() else {
        panic!("no failure dialog");
    };
    assert_eq!(ids, &[id]);
    let (operation, _, cause) = &app.failed_operations[&id];
    let body = operation.failed_message(cause);

    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(640.0, 360.0),
            Application::dialog(app).expect("the failure dialog is shown"),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render the dialog")
        .matches_image(PathBuf::from(artifacts).join(render))
        .expect("write the dialog render");
    }
    let _ = app.update(Message::DialogCancel);
    body.replace(['\u{2068}', '\u{2069}'], "")
}

#[test]
fn collisions_reach_the_failure_dialog_and_keep_existing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("one.jpg"), "1").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(dir);

    let body = fail_to_compress(
        &mut app,
        dir,
        &[photos.clone(), photos.join("one.jpg")],
        "compress-duplicate-entry.png",
    );
    assert!(
        body.starts_with(
            "Couldn't compress \"photos\" and 1 more\n\
                 \"photos/one.jpg\" would be added to the archive more than once."
        ),
        "{body}"
    );
    assert!(!dir.join("photos.zip").exists());

    // The name was free when the dialog offered "Create" and is taken by now.
    offer_to_compress(&mut app, dir, &[photos]);
    fs::write(dir.join("photos.zip"), "keep me").unwrap();
    let body = confirm_and_fail(&mut app, "compress-existing-output.png");
    assert_eq!(
        body,
        "Couldn't compress \"photos\"\n\
             \"photos.zip\" already exists and was not replaced. Choose another archive name."
    );
    assert_eq!(fs::read(dir.join("photos.zip")).unwrap(), b"keep me");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
}

#[test]
fn a_named_pipe_is_named_in_the_failure_dialog() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let settings = dir.join("settings");
    fs::create_dir(&settings).unwrap();
    fs::write(settings.join("plain.txt"), "plain").unwrap();
    let pipe =
        std::ffi::CString::new(settings.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `pipe` is a valid NUL-terminated string.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let mut app = app_in(dir);

    let body = fail_to_compress(&mut app, dir, &[settings], "compress-pipe.png");

    let expected = fl!("archive-zip-pipe", name = "settings/pipe");
    let expected = format!("Couldn't compress \"settings\"\n{expected}");
    assert_eq!(body, expected.replace(['\u{2068}', '\u{2069}'], ""));
    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["settings"]);
}

#[test]
fn history_names_every_socket_and_device_left_out() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("home");
    let agent = dir.join("settings/agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(dir.join("settings/plain.txt"), "plain").unwrap();
    let names = ["S.agent", "S.browser", "S.extra", "S.ssh", "log"];
    let _sockets = names[..4]
        .iter()
        .map(|name| std::os::unix::net::UnixListener::bind(agent.join(name)).unwrap())
        .collect::<Vec<_>>();
    std::os::unix::fs::symlink("/dev/null", agent.join("log")).unwrap();
    let mut app = app_in(&dir);
    compress(&mut app, &dir, "settings");
    let id = app.pending_operation_id;
    // The unrun task owns the primary controller: dropping it would cancel the operation
    let _queued = app.update_and_answer(Message::DialogComplete);
    let (operation, controller) = app.pending_operations[&id].clone();
    let (tx, _rx) = mpsc::channel(1);
    let done = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller))
        .unwrap();
    let _ = app.update(Message::PendingComplete(id, done));

    let text = fl!(
        "compressed-without-special",
        completed = fl!("compressed", items = 1, from = "home", to = "settings.zip"),
        names = names
            .map(|name| format!("\"settings/agent/{name}\""))
            .join(", ")
    );
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(480.0, 360.0),
        app.edit_history(),
    );
    if let Some(artifacts) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the history")
            .matches_image(PathBuf::from(artifacts).join("compress-left-out-history.png"))
            .expect("write the render");
    }
    assert!(ui.find(text.clone()).is_ok(), "{text}");
    assert!(app.dialog_pages.front().is_none());
    assert!(dir.join("settings.zip").exists());
}

#[test]
fn a_link_that_cannot_be_stored_is_named_in_the_failure_dialog() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    for (target, render) in [
        ("..", "compress-link-above.png"),
        ("gone", "compress-link-broken.png"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let project = dir.join("project");
        fs::create_dir(&project).unwrap();
        std::os::unix::fs::symlink(target, project.join("link")).unwrap();
        let mut app = app_in(&dir);

        let body = fail_to_compress(&mut app, &dir, &[project], render);

        let expected = if target == "gone" {
            fl!(
                "archive-link-broken",
                name = "project/link",
                target = "gone"
            )
        } else {
            let above = dir.to_string_lossy();
            fl!(
                "archive-link-above",
                name = "project/link",
                target = above.as_ref()
            )
        };
        let expected = format!("Couldn't compress \"project\"\n{expected}");
        assert_eq!(body, expected.replace(['\u{2068}', '\u{2069}'], ""));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}

#[test]
fn an_unreadable_file_behind_a_link_is_named_in_the_failure_dialog() {
    use std::os::unix::fs::PermissionsExt;

    if rustix::process::geteuid().is_root() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let project = dir.join("project");
    let private = dir.join("team/private.txt");
    fs::create_dir(&project).unwrap();
    fs::create_dir(dir.join("team")).unwrap();
    fs::write(&private, "private").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    std::os::unix::fs::symlink("../team", project.join("shared")).unwrap();
    let mut app = app_in(dir);

    let body = fail_to_compress(&mut app, dir, &[project], "compress-link-unreadable.png");

    assert_eq!(
        body,
        "Couldn't compress \"project\"\n\
         \"project/shared/private.txt\" could not be read, so no archive was created: \
         Permission denied (os error 13). Check that you are allowed to open it, or compress \
         the other items without it."
    );
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
}
