//! Leaving a hidden folder must not leave it selected where it is not drawn.

use super::compress_dialog_tests::app_in;
use super::*;
use cosmic::iced::futures::StreamExt;

struct Window {
    app: App,
    runtime: tokio::runtime::Runtime,
    root: tempfile::TempDir,
}

impl Window {
    /// A window on a folder holding `.config`, `projects` and two files, with that
    /// folder listed.
    fn new(show_hidden: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in [".config", "projects"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        for file in ["notes.txt", "todo.txt"] {
            fs::write(root.path().join(file), file).unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let guard = runtime.enter();
        let mut app = app_in(root.path());
        drop(guard);
        let entity = app.tab_model.active();
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.config.show_hidden = show_hidden;
        let mut window = Self { app, runtime, root };
        // The tab already stands on the folder, so only a reload lists it
        window.send(tab::Message::Reload);
        window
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

    /// Sends `message` to the tab and delivers the folder scan it starts.
    fn send(&mut self, message: tab::Message) {
        let _runtime = self.runtime.enter();
        let task = self
            .app
            .update_and_answer(Message::TabMessage(None, message));
        let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
            return;
        };
        let rescan = self.runtime.block_on(async {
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
        let _ = self.app.update(rescan);
    }

    fn go_to(&mut self, folder: &str) {
        let location = Location::Path(self.path(folder));
        self.send(tab::Message::Location(location));
    }

    fn click(&mut self, name: &str, modifiers: Modifiers) {
        let path = self.path(name);
        let index = self
            .tab()
            .items_opt()
            .unwrap()
            .iter()
            .position(|item| item.path_opt() == Some(&path))
            .expect("listed");
        self.app.modifiers = modifiers;
        for message in [
            tab::Message::Click(Some(index)),
            tab::Message::ClickRelease(Some(index)),
        ] {
            let _ = self.app.update(Message::TabMessage(None, message));
        }
        self.app.modifiers = Modifiers::empty();
    }

    /// The paths the file operation queued by `message` receives, in name order. The
    /// task that would run it is dropped, so the real trash is never touched.
    fn operation_paths(&mut self, message: Message) -> Vec<PathBuf> {
        let _runtime = self.runtime.enter();
        let queued = self.app.pending_operations.len();
        let _ = self.app.update(message);
        if self.app.pending_operations.len() == queued {
            return Vec::new();
        }
        let (operation, _) = self.app.pending_operations.values().last().unwrap();
        let Operation::Delete { paths } = operation else {
            panic!("unexpected operation {operation:?}");
        };
        let mut paths = paths.clone();
        paths.sort();
        paths
    }

    fn clipboard_paths(&mut self, message: Message) -> Vec<PathBuf> {
        let _runtime = self.runtime.enter();
        let _ = self.app.update(message);
        let ClipboardCache::Files(ClipboardPaste { paths, .. }) = &self.app.clipboard_cache else {
            panic!("nothing on the clipboard");
        };
        let mut paths = paths.clone();
        paths.sort();
        paths
    }

    fn selected(&self) -> Vec<PathBuf> {
        self.tab()
            .selected_locations()
            .into_iter()
            .filter_map(Location::into_path_opt)
            .collect()
    }
}

/// Up, Back and Forward, each from inside `folder` to its parent.
fn leave(window: &mut Window, folder: &str, check: impl Fn(&mut Window, &str)) {
    window.go_to(folder);
    window.send(tab::Message::LocationUp);
    check(window, "Up");

    window.go_to(folder);
    window.send(tab::Message::GoPrevious);
    check(window, "Back");

    // History ending with the folder and then its parent, one step back
    window.go_to(folder);
    window.go_to("");
    window.send(tab::Message::GoPrevious);
    window.send(tab::Message::GoNext);
    check(window, "Forward");
}

#[test]
fn leaving_a_hidden_folder_with_hidden_files_off_selects_nothing() {
    let mut window = Window::new(false);
    leave(&mut window, ".config", |window, way| {
        assert_eq!(
            window.tab().location,
            Location::Path(window.path("")),
            "{way}"
        );
        assert!(window.selected().is_empty(), "{way}");
        let deleted = window.operation_paths(Message::Delete(None));
        assert!(deleted.is_empty(), "{way}: {deleted:?}");
        assert!(window.app.dialog_pages.front().is_none(), "{way}");

        for modifiers in [Modifiers::CTRL, Modifiers::SHIFT] {
            // A click on empty space, so each round starts with nothing selected
            let _ = window
                .app
                .update(Message::TabMessage(None, tab::Message::Click(None)));
            window.click("notes.txt", modifiers);
            window.click("todo.txt", modifiers);
            let picked = [window.path("notes.txt"), window.path("todo.txt")];
            assert_eq!(window.clipboard_paths(Message::Cut(None)), picked, "{way}");
            assert_eq!(window.clipboard_paths(Message::Copy(None)), picked, "{way}");
            assert_eq!(
                window.operation_paths(Message::Delete(None)),
                picked,
                "{way}"
            );
        }
    });
}

#[test]
fn leaving_a_folder_that_is_drawn_selects_it() {
    for (show_hidden, folder) in [(true, ".config"), (true, "projects"), (false, "projects")] {
        let mut window = Window::new(show_hidden);
        leave(&mut window, folder, |window, way| {
            assert_eq!(
                window.operation_paths(Message::Delete(None)),
                [window.path(folder)],
                "{way} from {folder}, hidden files shown: {show_hidden}"
            );
        });
    }
}
