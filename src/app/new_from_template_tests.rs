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
