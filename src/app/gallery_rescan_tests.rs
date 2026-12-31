//! A folder that changes must not change which file the gallery shows and keys act on.

use super::compress_dialog_tests::app_in;
use super::*;
use cosmic::iced::futures::StreamExt;
use notify_debouncer_full::notify::event::{CreateKind, EventKind, RemoveKind};

struct Window {
    app: App,
    runtime: tokio::runtime::Runtime,
    root: tempfile::TempDir,
}

impl Window {
    /// A window on a folder holding the pictures `b.png`, `d.png` and `f.png`.
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for name in ["b.png", "d.png", "f.png"] {
            fs::write(root.path().join(name), name).unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let guard = runtime.enter();
        let app = app_in(root.path());
        drop(guard);
        let mut window = Self { app, runtime, root };
        // The tab already stands on the folder, so only a reload lists it
        window.rescan(Message::TabMessage(None, tab::Message::Reload));
        window
    }

    /// Opens the folder through a link in a new tab, with `selected` to select.
    fn open_linked_tab(&mut self, selected: Option<&str>) -> tempfile::TempDir {
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("pictures");
        std::os::unix::fs::symlink(self.root.path(), &link).unwrap();
        // The first tab moves away, so that a change in the folder rescans only the new one
        let first = self.app.tab_model.active();
        let tab = self.app.tab_model.data_mut::<Tab>(first).unwrap();
        tab.change_location(&Location::Path(links.path().to_path_buf()), None);
        let selected = selected.map(|name| vec![link.join(name)]);
        let _runtime = self.runtime.enter();
        let task = self.app.open_tab(Location::Path(link), true, selected);
        let task = Task::batch([task, self.app.answer()]);
        drop(_runtime);
        self.deliver(task);
        links
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(name)
    }

    fn tab(&self) -> &Tab {
        self.app
            .tab_model
            .data::<Tab>(self.app.tab_model.active())
            .unwrap()
    }

    fn index(&self, name: &str) -> usize {
        let path = self.path(name);
        let mut items = self.tab().items_opt().unwrap().iter();
        items
            .position(|item| item.path_opt() == Some(&path))
            .expect("listed")
    }

    /// Sends `message` and delivers the folder scan it starts.
    fn rescan(&mut self, message: Message) {
        let _runtime = self.runtime.enter();
        let task = self.app.update_and_answer(message);
        drop(_runtime);
        self.deliver(task);
    }

    /// Delivers the folder scan that `task` starts.
    fn deliver(&mut self, task: Task<Message>) {
        let _runtime = self.runtime.enter();
        let mut actions = cosmic::iced::runtime::task::into_stream(task).expect("a task");
        let scan = self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(action) = actions.next().await {
                    if let cosmic::iced::runtime::Action::Output(cosmic::Action::App(
                        message @ Message::TabRescan(..),
                    )) = action
                    {
                        return message;
                    }
                }
                panic!("no folder scan");
            })
            .await
            .expect("the folder scan did not finish")
        });
        let _ = self.app.update(scan);
    }

    fn changed(&mut self, kind: EventKind, name: &str) {
        let event = notify::Event::new(kind).add_path(self.path(name));
        self.rescan(Message::NotifyEvents(vec![DebouncedEvent::new(
            event,
            Instant::now(),
        )]));
    }

    fn add(&mut self, name: &str) {
        fs::write(self.path(name), name).unwrap();
        self.changed(EventKind::Create(CreateKind::File), name);
    }

    fn remove(&mut self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
        self.changed(EventKind::Remove(RemoveKind::File), name);
    }

    fn send(&mut self, message: tab::Message) {
        let _runtime = self.runtime.enter();
        let _ = self.app.update(Message::TabMessage(None, message));
    }

    /// Draws the list, which gives the items the positions that arrow keys move by.
    fn draw(&self) {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let _ = iced_test::Simulator::new(self.tab().view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ));
    }

    fn click(&mut self, name: &str, modifiers: Modifiers) {
        let index = self.index(name);
        self.app.modifiers = modifiers;
        self.send(tab::Message::Click(Some(index)));
        self.send(tab::Message::ClickRelease(Some(index)));
        self.app.modifiers = Modifiers::empty();
    }

    fn open_gallery(&mut self, name: &str) {
        self.click(name, Modifiers::empty());
        self.draw();
        self.send(tab::Message::GalleryToggle);
        assert!(self.tab().gallery);
    }

    /// The name of the picture the gallery draws.
    fn shown(&self) -> Option<String> {
        let tab = self.tab();
        let focus = tab.select_focus_id().filter(|_| tab.gallery)?;
        let mut items = tab.items_opt().unwrap().iter();
        items
            .find(|item| item.state.button_id == focus)
            .map(|item| item.name.clone())
    }

    fn selected(&self) -> Vec<PathBuf> {
        self.tab()
            .selected_locations()
            .into_iter()
            .filter_map(Location::into_path_opt)
            .collect()
    }

    /// The paths the file operation queued by Delete receives. The task that would run
    /// it is dropped, so the real trash is never touched.
    fn delete(&mut self) -> Vec<PathBuf> {
        let _runtime = self.runtime.enter();
        let queued = self.app.pending_operations.len();
        let _ = self.app.update(Message::Delete(None));
        if self.app.pending_operations.len() == queued {
            return Vec::new();
        }
        let (operation, _) = self.app.pending_operations.values().last().unwrap();
        let Operation::Delete { paths } = operation else {
            panic!("unexpected operation {operation:?}");
        };
        paths.clone()
    }
}

#[test]
fn a_file_added_before_the_shown_picture_leaves_it_shown_and_deleted() {
    let mut window = Window::new();
    window.open_gallery("d.png");
    let before = window.index("d.png");

    window.add("a.png");

    assert_ne!(window.index("d.png"), before, "the picture has moved");
    assert_eq!(window.shown().as_deref(), Some("d.png"));
    assert_eq!(window.selected(), [window.path("d.png")]);
    assert_eq!(window.delete(), [window.path("d.png")]);
}

#[test]
fn a_file_removed_before_the_shown_picture_leaves_it_shown_and_deleted() {
    let mut window = Window::new();
    window.open_gallery("d.png");

    window.remove("b.png");

    assert_eq!(window.shown().as_deref(), Some("d.png"));
    assert_eq!(window.delete(), [window.path("d.png")]);
}

#[test]
fn the_gallery_steps_on_from_the_shown_picture_after_a_rescan() {
    let mut window = Window::new();
    window.open_gallery("d.png");
    window.add("a.png");
    window.draw();

    window.send(tab::Message::ItemRight);

    assert_eq!(window.shown().as_deref(), Some("f.png"));
    assert_eq!(window.delete(), [window.path("f.png")]);
}

#[test]
fn delete_in_the_gallery_shows_the_next_picture_for_the_next_delete() {
    let mut window = Window::new();
    window.open_gallery("d.png");

    assert_eq!(window.delete(), [window.path("d.png")]);
    assert_eq!(window.shown().as_deref(), Some("f.png"));
    assert_eq!(window.selected(), [window.path("f.png")]);

    window.remove("d.png");
    window.draw();
    assert_eq!(window.shown().as_deref(), Some("f.png"));
    assert_eq!(window.delete(), [window.path("f.png")]);
    // There is no next one now
    assert_eq!(window.shown().as_deref(), Some("b.png"));
}

#[test]
fn the_gallery_closes_when_the_shown_picture_is_removed_from_outside() {
    let mut window = Window::new();
    window.open_gallery("d.png");

    window.remove("d.png");

    assert!(!window.tab().gallery);
    assert!(window.selected().is_empty());
    assert!(window.delete().is_empty());
}

#[test]
fn the_gallery_closes_rather_than_hide_what_else_is_selected() {
    let mut window = Window::new();
    window.click("b.png", Modifiers::empty());
    window.click("d.png", Modifiers::CTRL);
    window.draw();
    window.send(tab::Message::GalleryToggle);
    assert_eq!(window.shown().as_deref(), Some("d.png"));

    window.remove("d.png");

    assert!(!window.tab().gallery);
    assert_eq!(window.selected(), [window.path("b.png")]);

    window.draw();
    window.send(tab::Message::GalleryToggle);
    assert_eq!(window.shown().as_deref(), Some("b.png"));
    assert_eq!(window.delete(), [window.path("b.png")]);
}

#[test]
fn arrows_in_the_list_go_on_from_the_same_file_after_a_rescan() {
    let mut window = Window::new();
    window.click("d.png", Modifiers::empty());
    window.add("a.png");
    window.draw();

    window.send(tab::Message::ItemRight);

    assert_eq!(window.selected(), [window.path("f.png")]);
}

#[test]
fn shift_arrows_keep_their_start_after_a_rescan() {
    let mut window = Window::new();
    window.click("d.png", Modifiers::empty());
    window.add("a.png");
    window.draw();

    window.app.modifiers = Modifiers::SHIFT;
    window.send(tab::Message::ItemRight);

    assert_eq!(
        window.selected(),
        [window.path("d.png"), window.path("f.png")]
    );
}

#[test]
fn arrows_go_on_from_the_place_of_a_selected_file_that_disappeared() {
    let mut window = Window::new();
    window.add("h.png");
    window.click("d.png", Modifiers::empty());
    window.remove("d.png");
    assert!(window.selected().is_empty());
    window.draw();

    window.send(tab::Message::ItemRight);

    // `f.png` took its place, and the arrow moves on from there
    assert_eq!(window.selected(), [window.path("h.png")]);
}

#[test]
fn a_tab_opened_through_a_folder_link_keeps_the_picture_from_the_first_change() {
    let mut window = Window::new();
    let _links = window.open_linked_tab(None);
    window.open_gallery("d.png");

    window.add("a.png");

    assert_eq!(window.shown().as_deref(), Some("d.png"));
    assert_eq!(window.selected(), [window.path("d.png")]);
    assert_eq!(window.delete(), [window.path("d.png")]);
}

#[test]
fn a_tab_opened_through_a_folder_link_selects_what_it_was_asked_to_and_keeps_it() {
    let mut window = Window::new();
    let _links = window.open_linked_tab(Some("d.png"));
    assert_eq!(window.selected(), [window.path("d.png")]);

    window.add("a.png");
    window.draw();
    window.app.modifiers = Modifiers::SHIFT;
    window.send(tab::Message::ItemRight);

    assert_eq!(
        window.selected(),
        [window.path("d.png"), window.path("f.png")]
    );
}

#[test]
fn shift_click_selects_the_stretch_after_reload() {
    let mut window = Window::new();
    window.click("b.png", Modifiers::empty());
    window.rescan(Message::TabMessage(None, tab::Message::Reload));

    window.click("f.png", Modifiers::SHIFT);

    let all = ["b.png", "d.png", "f.png"].map(|name| window.path(name));
    assert_eq!(window.selected(), all);
}

#[test]
fn shift_click_selects_the_stretch_from_a_renamed_file() {
    let mut window = Window::new();
    window.click("d.png", Modifiers::empty());
    fs::rename(window.path("d.png"), window.path("e.png")).unwrap();
    window.changed(EventKind::Create(CreateKind::File), "e.png");

    window.click("f.png", Modifiers::SHIFT);

    assert_eq!(
        window.selected(),
        [window.path("e.png"), window.path("f.png")]
    );
}

#[test]
fn shift_click_starts_at_the_same_file_after_one_was_added() {
    let mut window = Window::new();
    window.click("d.png", Modifiers::empty());
    window.add("a.png");

    window.click("f.png", Modifiers::SHIFT);

    assert_eq!(
        window.selected(),
        [window.path("d.png"), window.path("f.png")]
    );
}

#[test]
fn a_finished_copy_leaves_the_gallery_on_its_picture() {
    let mut window = Window::new();
    let card = tempfile::tempdir().unwrap();
    let paths: Vec<_> = ["g.png", "h.png", "i.png"]
        .iter()
        .map(|name| {
            let path = card.path().join(name);
            fs::write(&path, name).unwrap();
            path
        })
        .collect();
    let operation = Operation::Copy {
        paths,
        to: window.path(""),
        verify: false,
    };
    let id = window.app.pending_operation_id;
    let guard = window.runtime.enter();
    // Queued as a paste does it; the test runs it, so that it ends when the test says
    drop(window.app.operation(operation.clone()));
    drop(guard);
    let (tx, _rx) = cosmic::iced::futures::channel::mpsc::channel(1024);
    let finished = compio::runtime::Runtime::new()
        .unwrap()
        .block_on(operation.perform(
            &Arc::new(tokio::sync::Mutex::new(tx)),
            Controller::default(),
        ))
        .unwrap();
    // The copies are listed while the job has not yet ended
    window.changed(EventKind::Create(CreateKind::File), "h.png");
    window.open_gallery("h.png");

    window.rescan(Message::PendingComplete(id, finished));

    assert_eq!(window.shown().as_deref(), Some("h.png"));
    assert_eq!(window.selected(), [window.path("h.png")]);
    assert_eq!(window.delete(), [window.path("h.png")]);
}
