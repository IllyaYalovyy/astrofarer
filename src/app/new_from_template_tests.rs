use super::compress_dialog_tests::app_in;
use super::*;

#[test]
fn choosing_a_template_creates_from_it_in_the_folder_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let (templates, shown) = (tmp.path().join("Templates"), tmp.path().join("shown"));
    fs::create_dir(&templates).unwrap();
    fs::create_dir(&shown).unwrap();
    let template = templates.join("Notes.txt");
    fs::write(&template, "notes").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(&shown);
    app.templates = Templates::from_dir(&templates);
    let chosen = app.templates.action_for(&template).unwrap();

    let _ = app.update(chosen.message(None));

    let queued: Vec<_> = app
        .pending_operations
        .values()
        .map(|(operation, _)| match operation {
            Operation::NewFromTemplate { template, to } => (template.clone(), to.clone()),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(queued, [(template.clone(), shown.clone())]);

    // A menu built before the templates changed does nothing
    fs::write(templates.join("Another.txt"), "").unwrap();
    app.templates.load(Some(&templates));
    let _ = app.update(chosen.message(None));
    assert_eq!(app.pending_operations.len(), 1);
}

#[test]
fn history_names_the_document_actually_created_from_the_template() {
    use cosmic::iced::futures::channel::mpsc;

    let tmp = tempfile::tempdir().unwrap();
    let (templates, shown) = (tmp.path().join("Templates"), tmp.path().join("shown"));
    fs::create_dir(&templates).unwrap();
    fs::create_dir(&shown).unwrap();
    let template = templates.join("Notes.txt");
    fs::write(&template, "notes").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let compio = compio::runtime::Runtime::new().unwrap();
    let mut app = app_in(&shown);
    app.templates = Templates::from_dir(&templates);
    let chosen = app.templates.action_for(&template).unwrap();

    for name in ["Notes.txt", "Notes (Copy 1).txt"] {
        let id = app.pending_operation_id;
        let _queued = app.update(chosen.message(None));
        let (operation, controller) = app.pending_operations[&id].clone();
        let (tx, _rx) = mpsc::channel(1);
        let result = compio
            .block_on(operation.perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller.clone()))
            .unwrap();
        let path = shown.join(name);
        assert_eq!(result.selected, std::slice::from_ref(&path));
        assert_eq!(controller.progress(), 1.0);
        assert_eq!(fs::read(path).unwrap(), b"notes");
        let _ = app.update(Message::PendingComplete(id, result));
        let expected = fl!("created", name = name, parent = "shown");
        assert_eq!(
            app.complete_operations[&id]
                .0
                .completed_text(&OperationSelection::default()),
            expected
        );
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(480.0, 640.0),
            app.edit_history(),
        )
        .find(expected)
        .expect("the actual created name is in history");
    }
    assert_eq!(fs::read(&template).unwrap(), b"notes");
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            cosmic::iced::Size::new(480.0, 640.0),
            app.edit_history(),
        )
        .snapshot(&cosmic::Theme::dark())
        .expect("render history")
        .matches_image(PathBuf::from(dir).join("history-template.png"))
        .expect("write history render");
    }
}

#[test]
fn a_menu_taking_the_focus_leaves_its_templates_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let template = tmp.path().join("Notes.txt");
    fs::write(&template, "notes").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let mut app = app_in(tmp.path());
    let window = window::Id::unique();
    app.core.set_main_window_id(Some(window));
    app.templates = Templates::from_dir(tmp.path());
    // The templates are read as gone while the menu shows them
    app.waiting_templates = Some(TemplateList::default());

    let _ = app.update(Message::Focused(window::Id::unique()));
    assert!(app.templates.action_for(&template).is_some());

    let _ = app.update(Message::Focused(window));
    assert!(app.templates.action_for(&template).is_none());
}
