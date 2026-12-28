use super::compress_dialog_tests::app_in;
use super::*;
use cosmic::iced::Size;
use cosmic::iced::futures::StreamExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const PANEL: Size = Size::new(480.0, 640.0);
const TIMEOUT: Duration = Duration::from_secs(20);

type Ui<'a> = iced_test::Simulator<'a, Message, cosmic::Theme, cosmic::Renderer>;

fn ui(element: Element<'_, Message>) -> Ui<'_> {
    iced_test::Simulator::with_size(iced_test::core::Settings::default(), PANEL, element)
}

/// Saves a picture to `KTASK_ARTIFACT_DIR` as `name` when it is set.
fn save(element: Element<'_, Message>, name: &str) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        ui(element)
            .snapshot(&cosmic::Theme::dark())
            .expect("render")
            .matches_image(PathBuf::from(dir).join(name))
            .expect("write the render");
    }
}

/// Runs `task` in the background, as the application would, and passes on its messages.
pub(super) fn run(task: Task<Message>, messages: &UnboundedSender<Message>) {
    let mut actions = cosmic::iced::runtime::task::into_stream(task).expect("a task with work");
    let messages = messages.clone();
    tokio::spawn(async move {
        while let Some(action) = actions.next().await {
            if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) = action {
                let _ = messages.send(message);
            }
        }
    });
}

pub(super) async fn next(messages: &mut UnboundedReceiver<Message>) -> Message {
    tokio::time::timeout(TIMEOUT, messages.recv())
        .await
        .expect("an operation reports in time")
        .expect("the operations still run")
}

pub(super) async fn until(what: &str, condition: impl Fn() -> bool) {
    tokio::time::timeout(TIMEOUT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {what}"));
}

/// A folder with the files `0`, `1`, … and an empty folder for the copy of each.
fn copies(dir: &Path, count: usize) -> Vec<(Operation, PathBuf)> {
    (0..count)
        .map(|i| {
            let (from, to) = (dir.join(i.to_string()), dir.join(format!("to-{i}")));
            fs::write(&from, format!("data {i}")).unwrap();
            fs::create_dir(&to).unwrap();
            let copied = to.join(i.to_string());
            let operation = Operation::Copy {
                paths: vec![from],
                to,
                verify: false,
            };
            (operation, copied)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_copies_wait_for_the_one_before_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_in(tmp.path());
    assert!(!app.config.queue_operations, "off unless asked for");
    let _ = app.update(Message::SetQueueOperations(true));
    let (tx, mut messages) = unbounded_channel();

    let (operations, copied): (Vec<_>, Vec<_>) = copies(tmp.path(), 4).into_iter().unzip();
    let first = app.pending_operation_id;
    let tasks: Vec<_> = operations.into_iter().map(|op| app.operation(op)).collect();
    // Paused before it starts, so that the first copy holds its turn
    let _ = app.update(Message::PendingPauseAll(true));
    for task in tasks {
        run(task, &tx);
    }
    let first_controller = app.pending_operations[&first].1.clone();
    until("the first copy pauses", || {
        first_controller.status() == ControllerStatus::Paused
    })
    .await;
    let _ = app.update(Message::ProgressTick);
    for id in first + 1..first + 4 {
        assert!(app.operation_queue.is_waiting(id));
        assert!(!app.pending_operations[&id].1.is_paused());
        assert!(!app.progress_trackers.contains_key(&id));
    }
    assert!(!app.progress_is_changing());
    assert!(ui(app.edit_history()).find(fl!("job-waiting")).is_ok());
    assert!(
        ui(app.footer().unwrap())
            .find(fl!("progress-state-paused"))
            .is_ok(),
        "waiting copies do not make a paused queue look busy"
    );
    save(app.edit_history(), "queue-panel.png");
    save(app.footer().unwrap(), "queue-footer.png");
    save(app.settings(), "queue-settings.png");

    // A quick action does not wait
    let folder = tmp.path().join("new folder");
    let task = app.operation(Operation::NewFolder {
        path: folder.clone(),
    });
    run(task, &tx);
    let done = next(&mut messages).await;
    assert!(matches!(done, Message::PendingComplete(id, _) if id == first + 4));
    assert!(folder.is_dir());
    let _ = app.update(done);

    // Cancelling a waiting copy ends it at once, without touching the disk
    let _ = app.update(Message::PendingCancel(first + 1));
    let cancelled = next(&mut messages).await;
    assert!(matches!(cancelled, Message::PendingError(id, _) if id == first + 1));
    let _ = app.update(cancelled);
    assert!(app.dialog_pages.front().is_none());
    assert!(copied.iter().all(|path| !path.exists()));

    let _ = app.update(Message::PendingPauseAll(false));
    for id in [first, first + 2, first + 3] {
        let done = next(&mut messages).await;
        assert!(
            matches!(done, Message::PendingComplete(done, _) if done == id),
            "{done:?} instead of {id}"
        );
        let _ = app.update(done);
    }
    assert!(app.pending_operations.is_empty());
    for (i, path) in copied.iter().enumerate() {
        if i == 1 {
            assert!(!path.exists());
        } else {
            assert_eq!(fs::read_to_string(path).unwrap(), format!("data {i}"));
        }
    }
}

/// Joined operations report only when all have ended, so a turn must not depend on the report.
#[tokio::test(flavor = "multi_thread")]
async fn joined_operations_get_through_the_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_in(tmp.path());
    let _ = app.update(Message::SetQueueOperations(true));
    let (tx, mut messages) = unbounded_channel();
    let (operations, copied): (Vec<_>, Vec<_>) = copies(tmp.path(), 3).into_iter().unzip();
    let task = app.join_operations(operations);
    run(task, &tx);
    let done = next(&mut messages).await;
    assert!(
        matches!(&done, Message::PendingResults(done, errors) if done.len() == 3 && errors.is_empty()),
        "{done:?}"
    );
    let _ = app.update(done);
    assert!(app.pending_operations.is_empty());
    assert!(copied.iter().all(|path| path.exists()));
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_the_queue_off_starts_what_waits() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_in(tmp.path());
    let _ = app.update(Message::SetQueueOperations(true));
    let (tx, mut messages) = unbounded_channel();
    let first = app.pending_operation_id;
    let tasks: Vec<_> = copies(tmp.path(), 2)
        .into_iter()
        .map(|(op, _)| app.operation(op))
        .collect();
    let _ = app.update(Message::PendingPause(first, true));
    for task in tasks {
        run(task, &tx);
    }
    assert!(app.operation_queue.is_waiting(first + 1));

    // As when another window changes the setting
    let mut config = app.config.clone();
    config.queue_operations = false;
    let _ = app.update(Message::Config(config));
    let done = next(&mut messages).await;
    assert!(matches!(done, Message::PendingComplete(id, _) if id == first + 1));
}
