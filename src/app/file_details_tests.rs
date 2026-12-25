use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::item::item_from_path;
use cosmic::iced::advanced::subscription::into_recipes;
use cosmic::iced::futures::StreamExt;

fn write_document(path: &Path, title: &str) {
    let mut archive = zip::ZipWriter::new(fs::File::create(path).unwrap());
    archive
        .start_file("meta.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    let meta = format!("<meta><title>{title}</title></meta>");
    std::io::Write::write_all(&mut archive, meta.as_bytes()).unwrap();
    archive.finish().unwrap();
}

/// Lists `paths` in the active tab, the first one selected.
fn list(app: &mut App, paths: &[&Path]) {
    let entity = app.tab_model.active();
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    let items = paths
        .iter()
        .map(|path| item_from_path(path.to_path_buf(), IconSizes::default()).unwrap())
        .collect();
    tab.set_items(items);
    tab.items_opt.as_mut().unwrap()[0].state.selected = true;
}

/// The file details that the app's subscriptions deliver within `time`.
async fn read_details(app: &App, time: Duration) -> Option<Message> {
    let streams = into_recipes(app.subscription())
        .into_iter()
        .map(|recipe| recipe.stream(futures::stream::pending().boxed()));
    let mut messages = futures::stream::select_all(streams);
    tokio::time::timeout(time, async {
        loop {
            let message = messages.next().await?;
            if matches!(
                message,
                Message::TabMessage(_, tab::Message::FileDetails(..))
            ) {
                return Some(message);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn shows(app: &App, line: &str) -> bool {
    let drawer = app.context_drawer().expect("Details is open");
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(360.0, 1200.0),
        drawer.content,
    );
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui.snapshot(&cosmic::Theme::dark())
            .unwrap()
            .matches_image(PathBuf::from(dir).join("file-details.png"))
            .unwrap();
    }
    ui.find(line).is_ok()
}

#[test]
fn details_pane_reads_the_selected_file_while_it_is_shown() {
    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_secs(1);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let temp = tempfile::tempdir().unwrap();
    let document = temp.path().join("plan.odt");
    let other = temp.path().join("other.odt");
    write_document(&document, "Plan");
    write_document(&other, "Other");
    let title = |value: &str| fl!("detail-title", value = value);

    let mut app = app_in(temp.path());
    list(&mut app, &[&document, &other]);
    app.context_page = ContextPage::Preview(None, PreviewKind::Selected);

    app.core.window.show_context = false;
    assert!(runtime.block_on(read_details(&app, SHORT)).is_none());

    app.core.window.show_context = true;
    assert!(!shows(&app, &title("Plan")));
    let message = runtime.block_on(read_details(&app, LONG)).expect("details");
    let _ = app.update(message);
    assert!(shows(&app, &title("Plan")));
    // Read once
    assert!(runtime.block_on(read_details(&app, SHORT)).is_none());

    // The old details stay until the changed file has been read again
    write_document(&document, "Longer plan");
    list(&mut app, &[&document, &other]);
    assert!(shows(&app, &title("Plan")));
    let message = runtime.block_on(read_details(&app, LONG)).expect("details");
    let _ = app.update(message);
    assert!(shows(&app, &title("Longer plan")));
    assert!(!shows(&app, &title("Other")));
}
