//! Closing the window while jobs are paused, wait for an answer or still run.

use super::compress_dialog_tests::app_in;
use super::operation_queue_tests::{next, run, until};
use super::*;
use crate::operation::active_copy::SmallFixture;
use crate::operation::reader::throttle::Throttle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// More than the staging threshold of [`SmallFixture`], far below the real one.
const SIZE: usize = 1024 * 1024;

fn data() -> Vec<u8> {
    (0..SIZE).map(|i| (i % 251) as u8).collect()
}

/// An application with an open window, and the channel its jobs report to.
struct Window {
    app: App,
    tx: UnboundedSender<Message>,
    messages: UnboundedReceiver<Message>,
}

impl Window {
    fn new(dir: &Path) -> Self {
        let mut app = app_in(dir);
        app.core.set_main_window_id(Some(window::Id::unique()));
        let (tx, messages) = unbounded_channel();
        Self { app, tx, messages }
    }

    fn update(&mut self, message: Message) {
        let _ = self.app.update(message);
    }

    fn copy(&mut self, from: &Path, to: &Path) -> (u64, Controller) {
        self.start(Operation::Copy {
            paths: vec![from.to_path_buf()],
            to: to.to_path_buf(),
            verify: false,
        })
    }

    fn start(&mut self, operation: Operation) -> (u64, Controller) {
        let id = self.app.pending_operation_id;
        let task = self.app.operation(operation);
        run(task, &self.tx);
        (id, self.app.pending_operations[&id].1.clone())
    }

    /// Pauses the job that `held` keeps in the middle of its file, and waits for Paused.
    async fn pause(&mut self, id: u64, controller: &Controller, held: Throttle) {
        until("the copy is under way", || {
            controller.snapshot().bytes_done > 0
        })
        .await;
        self.update(Message::PendingPause(id, true));
        drop(held);
        until("the copy pauses", || {
            controller.status() == ControllerStatus::Paused
        })
        .await;
    }

    /// Handles what the jobs report until none is left, and waits for the application to ask
    /// to exit.
    async fn finish(&mut self) {
        while !self.app.pending_operations.is_empty() {
            let message = next(&mut self.messages).await;
            let task = self.app.update(message);
            if self.app.pending_operations.is_empty() {
                run(task, &self.tx);
            }
        }
        while !matches!(next(&mut self.messages).await, Message::MaybeExit) {}
        assert!(self.app.dialog_pages.front().is_none());
    }
}

/// `source` holding [`data`] and an empty folder `target`.
fn fixture(dir: &Path) -> (PathBuf, PathBuf) {
    let (source, target) = (dir.join("source.bin"), dir.join("target"));
    fs::write(&source, data()).unwrap();
    fs::create_dir(&target).unwrap();
    (source, target)
}

/// The names in `dir`, hidden ones too.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_window_removes_a_paused_copy() {
    for staged in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (source, target) = fixture(tmp.path());
        let _stage = staged.then(|| SmallFixture::new(&target));
        let mut window = Window::new(tmp.path());
        let held = Throttle::holding(&source, 1);
        let (id, controller) = window.copy(&source, &target);
        window.pause(id, &controller, held).await;
        // A staged copy holds its name and writes beside it
        let left = names(&target);
        assert_eq!(left.len(), if staged { 2 } else { 1 }, "{left:?}");

        window.update(Message::WindowClose);
        window.finish().await;

        assert_eq!(names(&target), Vec::<String>::new(), "staged: {staged}");
        assert_eq!(fs::read(&source).unwrap(), data());
        assert_eq!(
            window.app.failed_operations[&id].1.1,
            ControllerStatus::Cancelled
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_window_cancels_a_job_at_the_replace_question() {
    let tmp = tempfile::tempdir().unwrap();
    let (source, target) = fixture(tmp.path());
    fs::write(target.join("source.bin"), "old").unwrap();
    let mut window = Window::new(tmp.path());
    let (id, _) = window.copy(&source, &target);
    let question = next(&mut window.messages).await;
    window.update(question);
    assert!(matches!(
        window.app.dialog_pages.front(),
        Some(DialogPage::Replace { .. })
    ));

    window.update(Message::WindowClose);
    window.finish().await;

    assert_eq!(names(&target), ["source.bin"]);
    assert_eq!(
        fs::read_to_string(target.join("source.bin")).unwrap(),
        "old"
    );
    assert_eq!(
        window.app.failed_operations[&id].1.1,
        ControllerStatus::Cancelled
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_comes_after_the_window_closed_cancels_its_job() {
    let tmp = tempfile::tempdir().unwrap();
    let (source, target) = fixture(tmp.path());
    fs::write(target.join("source.bin"), "old").unwrap();
    let mut window = Window::new(tmp.path());
    let _ = window.copy(&source, &target);
    window.update(Message::WindowClose);
    let question = next(&mut window.messages).await;
    assert!(matches!(
        question,
        Message::DialogPush(DialogPage::Replace { .. }, _)
    ));
    window.update(question);
    window.finish().await;
    assert_eq!(
        fs::read_to_string(target.join("source.bin")).unwrap(),
        "old"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_window_cancels_what_is_queued_behind_a_stalled_job() {
    for asking in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (source, target) = fixture(tmp.path());
        let queued = tmp.path().join("queued");
        fs::create_dir(&queued).unwrap();
        let mut window = Window::new(tmp.path());
        window.update(Message::SetQueueOperations(true));
        let held = (!asking).then(|| Throttle::holding(&source, 1));
        if asking {
            fs::write(target.join("source.bin"), "old").unwrap();
        }
        let (first, controller) = window.copy(&source, &target);
        let (second, _) = window.copy(&source, &queued);
        if let Some(held) = held {
            window.pause(first, &controller, held).await;
        } else {
            let question = next(&mut window.messages).await;
            window.update(question);
        }
        assert!(window.app.operation_queue.is_waiting(second));

        window.update(Message::WindowClose);
        window.finish().await;

        assert_eq!(names(&queued), Vec::<String>::new(), "asking: {asking}");
        assert_eq!(fs::read(&source).unwrap(), data());
        assert_eq!(
            window.app.failed_operations[&second].1.1,
            ControllerStatus::Cancelled
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn running_and_queued_copies_finish_after_the_window_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let (source, target) = fixture(tmp.path());
    let queued = tmp.path().join("queued");
    fs::create_dir(&queued).unwrap();
    let mut window = Window::new(tmp.path());
    window.update(Message::SetQueueOperations(true));
    let held = Throttle::holding(&source, 1);
    let (_, controller) = window.copy(&source, &target);
    let _ = window.copy(&source, &queued);
    until("the copy is under way", || {
        controller.snapshot().bytes_done > 0
    })
    .await;

    window.update(Message::WindowClose);
    assert!(!controller.is_cancelled());
    drop(held);
    window.finish().await;

    for folder in [target, queued] {
        assert_eq!(fs::read(folder.join("source.bin")).unwrap(), data());
    }
}

/// Nobody sees the message in the window or History then.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_not_restored_after_the_window_closed_is_told_on_the_desktop() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("system.tar");
    super::extract_tests::tar_with_devices(&archive, &["dev/null"]);
    let mut window = Window::new(tmp.path());
    let held = Throttle::holding(&archive, 1);
    let (id, _) = window.start(Operation::Extract {
        paths: Box::new([archive]),
        to: tmp.path().to_path_buf(),
        password: None,
        progress: Default::default(),
    });

    window.update(Message::WindowClose);
    drop(held);
    window.finish().await;

    assert!(window.app.complete_operations.contains_key(&id));
    let shown = LASTING_NOTIFICATIONS.take();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let shown = shown[0].replace(['\u{2068}', '\u{2069}'], "");
    assert!(
        shown.contains(". Not restored: \"system/dev/null\". Devices"),
        "{shown}"
    );
}

/// Nobody sees the message in the window or History then.
#[tokio::test(flavor = "multi_thread")]
async fn a_socket_left_out_after_the_window_closed_is_told_on_the_desktop() {
    for (with_socket, close) in [(true, true), (false, true), (true, false)] {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("settings");
        fs::create_dir_all(folder.join("agent")).unwrap();
        fs::write(folder.join("data"), data()).unwrap();
        let _socket = with_socket.then(|| {
            std::os::unix::net::UnixListener::bind(folder.join("agent/S.gpg-agent")).unwrap()
        });
        let mut window = Window::new(tmp.path());
        let held = Throttle::holding(&folder.join("data"), 1);
        let (id, controller) = window.start(Operation::Compress {
            paths: vec![folder],
            to: tmp.path().join("settings.tgz"),
            archive_type: ArchiveType::Tgz,
            level: Default::default(),
            threads: Default::default(),
            password: None,
        });
        until("the compression is under way", || {
            controller.snapshot().bytes_done > 0
        })
        .await;

        if close {
            window.update(Message::WindowClose);
        }
        drop(held);
        window.finish().await;

        assert!(window.app.complete_operations.contains_key(&id));
        assert!(tmp.path().join("settings.tgz").exists());
        let shown: Vec<_> = LASTING_NOTIFICATIONS
            .take()
            .into_iter()
            .map(|text| text.replace(['\u{2068}', '\u{2069}'], ""))
            .collect();
        let parent = tmp.path().file_name().unwrap().to_str().unwrap();
        let expected = format!(
            "Compressed 1 item from \"{parent}\" to \"settings.tgz\". Left out, because an \
             archive cannot hold sockets, devices or links to them: \"settings/agent/S.gpg-agent\""
        );
        let expected = (with_socket && close).then_some(expected);
        assert_eq!(shown, Vec::from_iter(expected), "{with_socket} {close}");
    }
}
