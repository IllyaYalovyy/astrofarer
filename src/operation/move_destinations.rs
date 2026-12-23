use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::{Controller, OperationError, unique_paths, wrap_compio_spawn_error};

type EntryId = (u64, u64);

/// Names promised to items, and entries that this move has already put in place.
#[derive(Default)]
pub(super) struct MoveDestinations {
    reserved: HashSet<PathBuf>,
    delivered: HashSet<PathBuf>,
    delivered_entries: HashSet<EntryId>,
    last_completed: Option<(PathBuf, PathBuf)>,
}

impl MoveDestinations {
    pub(super) async fn plan(
        &mut self,
        paths: Vec<PathBuf>,
        directory: &Path,
        controller: &Controller,
    ) -> Result<Vec<(PathBuf, PathBuf)>, OperationError> {
        let batch = paths.len() > 1;
        let mut claimed = HashSet::new();
        for from in &paths {
            check(controller).await?;
            if let Some(name) = from.file_name() {
                let plain = directory.join(name);
                self.reserve(&plain);
                if batch && from.parent() == Some(directory) {
                    self.delivered(&plain, controller).await?;
                }
            }
        }
        let mut pairs = Vec::with_capacity(paths.len());
        for from in paths {
            check(controller).await?;
            let Some(name) = from.file_name() else {
                continue;
            };
            let plain = directory.join(name);
            let to = if from.parent() != Some(directory)
                && (!claimed.insert(plain.clone()) || self.delivered.contains(&plain))
            {
                self.keep_both(&from, directory, controller).await?
            } else {
                plain
            };
            pairs.push((from, to));
        }
        Ok(pairs)
    }

    pub(super) fn reserve(&mut self, path: &Path) {
        self.reserved.insert(path.to_path_buf());
    }

    pub(super) fn record_completed(&mut self, from: &Path, to: &Path) {
        self.last_completed = Some((from.to_path_buf(), to.to_path_buf()));
    }

    pub(super) fn last_completed(&self) -> Option<(&Path, &Path)> {
        self.last_completed
            .as_ref()
            .map(|(from, to)| (from.as_path(), to.as_path()))
    }

    fn record_delivered(&mut self, path: &Path, id: Option<EntryId>) {
        self.delivered.insert(path.to_path_buf());
        self.delivered_entries.extend(id);
    }

    pub(super) async fn delivered(
        &mut self,
        path: &Path,
        controller: &Controller,
    ) -> Result<(), OperationError> {
        let id = read_entry_id(path, controller).await?;
        self.record_delivered(path, id);
        Ok(())
    }

    fn contains_delivered(&self, key: &Path, id: Option<EntryId>) -> bool {
        self.delivered.contains(key) || id.is_some_and(|id| self.delivered_entries.contains(&id))
    }

    /// A reserved name can acquire a filesystem alias after planning, when another item
    /// arrives. Treat it like a duplicate rather than offering to replace our own output.
    pub(super) async fn redirect(
        &mut self,
        from: &Path,
        to: &Path,
        controller: &Controller,
    ) -> Result<Option<PathBuf>, OperationError> {
        let Some(parent) = to.parent() else {
            return Ok(None);
        };
        let id = if self.delivered.contains(to) || self.delivered_entries.is_empty() {
            None
        } else {
            read_entry_id(to, controller).await?
        };
        if self.contains_delivered(to, id) {
            self.keep_both(from, parent, controller).await.map(Some)
        } else {
            Ok(None)
        }
    }

    pub(super) async fn keep_both(
        &mut self,
        from: &Path,
        parent: &Path,
        controller: &Controller,
    ) -> Result<PathBuf, OperationError> {
        check(controller).await?;
        let is_dir = compio::fs::metadata(from)
            .await
            .is_ok_and(|entry| entry.is_dir());
        for spellings in unique_paths(from, parent, is_dir) {
            let mut spellings = spellings.peekable();
            while let Some(candidate) = spellings.next() {
                check(controller).await?;
                if self.reserved.contains(&candidate) {
                    break;
                }
                match checked_probe(&candidate, controller).await? {
                    Ok(_) => break,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        self.reserve(&candidate);
                        return Ok(candidate);
                    }
                    // The drive takes no name this long
                    Err(err)
                        if err.kind() == io::ErrorKind::InvalidFilename
                            && spellings.peek().is_some() => {}
                    Err(err) => {
                        return Err(OperationError::from_err(
                            format!("failed to check destination {}: {err}", candidate.display()),
                            controller,
                        ));
                    }
                }
            }
        }
        unreachable!("numbered names")
    }
}

/// Inode identity can recognize an existing short name on VFAT without relying on the
/// spelling reported by a lookup. Distinct hard links can have their own destinations.
fn entry_id(metadata: fs::Metadata) -> Option<EntryId> {
    use std::os::unix::fs::MetadataExt;
    (metadata.is_dir() || metadata.nlink() == 1).then(|| (metadata.dev(), metadata.ino()))
}

async fn read_entry_id(
    path: &Path,
    controller: &Controller,
) -> Result<Option<EntryId>, OperationError> {
    Ok(checked_probe(path, controller)
        .await?
        .ok()
        .and_then(entry_id))
}

/// Pausing waits on the runtime. Each blocking worker returns after its one lookup.
async fn checked_probe(
    path: &Path,
    controller: &Controller,
) -> Result<io::Result<fs::Metadata>, OperationError> {
    check(controller).await?;
    let path = path.to_owned();
    let metadata = compio::runtime::spawn_blocking(move || probe(&path))
        .await
        .map_err(wrap_compio_spawn_error)?;
    check(controller).await?;
    Ok(metadata)
}

async fn check(controller: &Controller) -> Result<(), OperationError> {
    controller
        .check()
        .await
        .map_err(|state| OperationError::from_state(state, controller))
}

pub(super) fn probe(path: &Path) -> std::io::Result<fs::Metadata> {
    #[cfg(test)]
    tests::before_probe(path)?;
    path.symlink_metadata()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{DialogPage, Message};
    use crate::fl;
    use crate::operation::recursive::{Context, Method, OpFlow};
    use crate::operation::{Operation, ReplaceResult, rename_move_items};
    use cosmic::iced::futures::StreamExt;
    use cosmic::iced::futures::channel::{mpsc, oneshot};
    use cosmic::iced::futures::future::{Either, select};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, mpsc as thread_channel};
    use std::time::Duration;
    use test_log::test;

    type ProbeHook = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;
    static HOOKS: Mutex<Vec<(PathBuf, ProbeHook)>> = Mutex::new(Vec::new());

    struct Hook(PathBuf);

    impl Hook {
        fn install(dir: &Path, hook: impl Fn(&Path) + Send + Sync + 'static) -> Self {
            Self::fallible(dir, move |path| {
                hook(path);
                Ok(())
            })
        }

        fn fallible(
            dir: &Path,
            hook: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
        ) -> Self {
            HOOKS.lock().unwrap().push((dir.to_owned(), Arc::new(hook)));
            Self(dir.to_owned())
        }
    }

    impl Drop for Hook {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().retain(|(dir, _)| *dir != self.0);
        }
    }

    pub(super) fn before_probe(path: &Path) -> io::Result<()> {
        let hook = HOOKS
            .lock()
            .unwrap()
            .iter()
            .find(|(dir, _)| path.starts_with(dir))
            .map(|(_, hook)| hook.clone());
        hook.map_or(Ok(()), |hook| hook(path))
    }

    async fn move_job(
        paths: Vec<PathBuf>,
        to: PathBuf,
        controller: Controller,
    ) -> Result<crate::operation::OperationSelection, OperationError> {
        let (tx, messages) = mpsc::channel(1);
        drop(messages);
        Operation::Move {
            paths,
            to,
            cross_device_copy: false,
            verify: false,
        }
        .perform(&Arc::new(tokio::sync::Mutex::new(tx)), controller)
        .await
    }

    #[test]
    fn paused_move_planning_releases_the_only_blocking_worker() {
        use super::super::ControllerStatus;
        use std::time::Instant;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in ["x", "y", "batch", "unrelated"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let [x, y, other] = ["x/a", "y/a", "b"].map(|name| root.join(name));
        for (path, content) in [(&x, "x"), (&y, "y"), (&other, "unrelated")] {
            fs::write(path, content).unwrap();
        }
        let batch = root.join("batch");
        let occupied = batch.join(format!("a ({} 1)", fl!("copy_noun")));
        fs::write(&occupied, "old").unwrap();
        let controller = Controller::default();
        let pause = controller.clone();
        let _pause_on_probe = Hook::install(&occupied, move |_| pause.pause());

        let (reached, paused) = oneshot::channel();
        let (finished, done) = thread_channel::channel();
        let watch = controller.clone();
        let watchdog = std::thread::spawn(move || {
            let start = Instant::now();
            while watch.status() != ControllerStatus::Paused
                && start.elapsed() < Duration::from_secs(10)
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = reached.send(watch.status() == ControllerStatus::Paused);
            // A blocked dispatch cannot poll a timeout on the Compio runtime.
            if done.recv_timeout(Duration::from_secs(10)).is_err() {
                watch.cancel();
            }
        });

        let mut proactor = compio::driver::ProactorBuilder::new();
        proactor.thread_pool_limit(1);
        let runtime = compio::runtime::RuntimeBuilder::new()
            .with_proactor(proactor)
            .build()
            .unwrap();
        let unrelated = root.join("unrelated");
        let (batch_result, unrelated_result) = runtime.block_on(async {
            let run = move_job(
                vec![x.clone(), y.clone()],
                batch.clone(),
                controller.clone(),
            );
            let concurrent = async {
                if !paused.await.unwrap() {
                    controller.cancel();
                    return None;
                }
                let result = move_job(vec![other], unrelated.clone(), Controller::default()).await;
                let stayed_paused = controller.status() == ControllerStatus::Paused
                    && x.exists()
                    && y.exists()
                    && !batch.join("a").exists();
                controller.unpause();
                Some((result, stayed_paused))
            };
            cosmic::iced::futures::join!(run, concurrent)
        });
        let _ = finished.send(());
        watchdog.join().unwrap();
        let (unrelated_result, stayed_paused) = unrelated_result.expect("planning reached pause");
        unrelated_result.unwrap();
        assert!(
            stayed_paused,
            "unrelated move must finish while planning is paused"
        );
        assert_eq!(fs::read(unrelated.join("b")).unwrap(), b"unrelated");
        batch_result.unwrap();
        assert!(!x.exists() && !y.exists());
        assert_eq!(fs::read(batch.join("a")).unwrap(), b"x");
        assert_eq!(fs::read(occupied).unwrap(), b"old");
        assert_eq!(
            fs::read(batch.join(format!("a ({} 2)", fl!("copy_noun")))).unwrap(),
            b"y"
        );
    }

    #[test(compio::test)]
    async fn unrelated_single_move_finishes_during_batch_identity_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let batch = tmp.path().join("batch");
        let unrelated = tmp.path().join("unrelated");
        fs::create_dir(&batch).unwrap();
        fs::create_dir(&unrelated).unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|name| tmp.path().join(name));
        for path in [&a, &b, &c] {
            fs::write(path, path.file_name().unwrap().as_encoded_bytes()).unwrap();
        }
        let (started_tx, started_rx) = oneshot::channel();
        let started_tx = Mutex::new(Some(started_tx));
        let (release_tx, release_rx) = thread_channel::channel();
        let release_rx = Mutex::new(release_rx);
        let first = batch.join("a");
        let _slow = Hook::install(&batch, move |path| {
            if path == first
                && let Some(started) = started_tx.lock().unwrap().take()
            {
                assert_eq!(fs::read(path).unwrap(), b"a", "rename already acknowledged");
                started.send(()).unwrap();
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the unrelated job should finish before the lookup is released");
            }
        });
        let _no_probe = Hook::install(&unrelated, |_| {
            panic!("single move needs no identity probe")
        });
        let controller = Controller::default();
        let pairs = vec![(a, batch.join("a")), (b, batch.join("b"))];
        let mut destinations = MoveDestinations::default();
        let mut selection = crate::operation::OperationSelection::default();
        let moves = rename_move_items(
            pairs,
            &mut destinations,
            &mut selection,
            &controller,
            async |from, to| compio::fs::rename(from, to).await,
        );
        let other = async {
            started_rx.await.unwrap();
            move_job(vec![c.clone()], unrelated.clone(), Controller::default())
                .await
                .unwrap();
            assert!(!c.exists());
            assert_eq!(fs::read(unrelated.join("c")).unwrap(), b"c");
            release_tx.send(()).unwrap();
        };
        let (moves, ()) = cosmic::iced::futures::join!(moves, other);
        assert_eq!(moves.unwrap().0, 2);
        assert_eq!(fs::read(batch.join("b")).unwrap(), b"b");
    }

    #[test(compio::test)]
    async fn unrelated_move_finishes_while_a_move_dialog_is_prepared() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let from = tmp.path().join("a");
        let other = tmp.path().join("b");
        fs::write(&from, "incoming").unwrap();
        fs::write(&other, "other").unwrap();
        std::os::unix::fs::symlink("missing", dest.join("a")).unwrap();

        let (started, waiting) = oneshot::channel();
        let started = Mutex::new(Some(started));
        let (release, held) = thread_channel::channel();
        let held = Mutex::new(held);
        let _pause = Hook::install(&from, move |_| {
            started.lock().unwrap().take().unwrap().send(()).unwrap();
            held.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("unrelated move must finish before the dialog lookup is released");
        });
        let (tx, mut messages) = mpsc::channel(1);
        let tx = Arc::new(tokio::sync::Mutex::new(tx));
        let operation = Operation::Move {
            paths: vec![from.clone()],
            to: dest.clone(),
            cross_device_copy: false,
            verify: false,
        };
        let dialog = async {
            let Either::Left((Ok(()), _)) = select(waiting, Box::pin(messages.next())).await else {
                panic!("the dialog should wait for the source lookup");
            };
            move_job(vec![other.clone()], dest.clone(), Controller::default())
                .await
                .unwrap();
            assert!(!other.exists());
            assert_eq!(fs::read(dest.join("b")).unwrap(), b"other");
            release.send(()).unwrap();
            let Some(Message::DialogPush(DialogPage::Replace { tx, .. }, _)) =
                messages.next().await
            else {
                panic!("expected the existing Replace dialog");
            };
            tx.send(ReplaceResult::Skip(false)).await.unwrap();
        };
        let run = async move { operation.perform(&tx, Controller::default()).await };
        let (result, ()) = cosmic::iced::futures::join!(run, dialog);
        result.unwrap();
        assert_eq!(fs::read(from).unwrap(), b"incoming");
        assert_eq!(fs::read_link(dest.join("a")).unwrap(), Path::new("missing"));
    }

    #[test(compio::test)]
    async fn cancel_during_conflict_lookup_preserves_the_next_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let [a, b] = ["a", "b"].map(|name| {
            let from = tmp.path().join(name);
            let to = dest.join(name);
            fs::write(&from, name).unwrap();
            fs::write(&to, "old").unwrap();
            (from, to)
        });
        let applying = Arc::new(AtomicBool::new(false));
        let checking = applying.clone();
        let next = b.1.clone();
        let controller = Controller::default();
        let stop = controller.clone();
        let _cancel = Hook::install(&b.1, move |_| {
            if checking.load(Ordering::Relaxed) {
                stop.cancel();
            }
        });
        let mut context = Context::new(controller.clone())
            .on_replace(|_, _| Box::pin(async { ReplaceResult::Replace(true) }))
            .on_progress(move |op, _| {
                if op.to == next {
                    applying.store(true, Ordering::Relaxed);
                }
            });
        let method = || Method::Move {
            cross_device_copy: false,
        };
        let outcome = context
            .recursive_copy_or_move([a.clone(), b.clone()], method())
            .await;
        assert!(outcome.is_err() && controller.is_cancelled());
        assert_eq!(fs::read(&a.1).unwrap(), b"a");
        assert_eq!(fs::read(&b.1).unwrap(), b"old");
        assert_eq!(fs::read(&b.0).unwrap(), b"b");
        drop(_cancel);

        Context::new(Controller::default())
            .on_replace(|_, _| Box::pin(async { ReplaceResult::Replace(false) }))
            .recursive_copy_or_move([b.clone()], method())
            .await
            .unwrap();
        assert!(!b.0.exists());
        assert_eq!(fs::read(b.1).unwrap(), b"b");
    }

    #[test(compio::test)]
    async fn cancelled_publication_does_not_start_identity_lookup() {
        for recursive in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dest = tmp.path().join("dest");
            fs::create_dir(&dest).unwrap();
            let [a, b] = ["a", "b"].map(|name| {
                let from = tmp.path().join(name);
                fs::write(&from, name).unwrap();
                (from, dest.join(name))
            });
            let controller = Controller::default();
            let stopped = controller.clone();
            let probed_after_stop = Arc::new(AtomicBool::new(false));
            let probed = probed_after_stop.clone();
            let no_probe = Hook::install(&dest, move |_| {
                if stopped.is_cancelled() {
                    probed.store(true, Ordering::Relaxed);
                }
            });
            let stop = controller.clone();
            if recursive {
                let mut context = Context::new(controller.clone());
                context.after_link = Some(Box::new(move || stop.cancel()));
                let result = context
                    .recursive_copy_or_move(
                        [a.clone(), b.clone()],
                        Method::Move {
                            cross_device_copy: false,
                        },
                    )
                    .await;
                assert!(result.is_err());
                assert_eq!(
                    fs::read(&a.0).unwrap(),
                    b"a",
                    "source cleanup waits for the batch"
                );
            } else {
                let result = rename_move_items(
                    vec![a.clone(), b.clone()],
                    &mut MoveDestinations::default(),
                    &mut crate::operation::OperationSelection::default(),
                    &controller,
                    async |from, to| {
                        let result = compio::fs::rename(from, to).await;
                        stop.cancel();
                        result
                    },
                )
                .await;
                assert!(result.is_err());
                assert!(!a.0.exists());
            }
            assert!(controller.is_cancelled());
            assert!(!probed_after_stop.load(Ordering::Relaxed));
            assert_eq!(fs::read(a.1).unwrap(), b"a");
            assert_eq!(fs::read(&b.0).unwrap(), b"b");
            assert!(!b.1.exists());
            drop(no_probe);
            move_job(vec![b.0.clone()], dest, Controller::default())
                .await
                .unwrap();
            assert!(!b.0.exists());
            assert_eq!(fs::read(b.1).unwrap(), b"b");
        }
    }

    #[test(compio::test)]
    async fn cancelled_move_stops_probing_plain_and_numbered_names() {
        for numbered in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let to = tmp.path().join("dest");
            fs::create_dir(&to).unwrap();
            let mut paths = ["x", "y", "z"].map(|name| {
                let folder = tmp.path().join(name);
                fs::create_dir(&folder).unwrap();
                let path = folder.join("a");
                fs::write(&path, name).unwrap();
                path
            });
            if !numbered {
                // Plain names only need an advance lookup when already in place.
                fs::rename(&paths[0], to.join("a")).unwrap();
                paths[0] = to.join("a");
            }
            let controller = Controller::default();
            let observed = Arc::new(Mutex::new(Vec::new()));
            let cancel_at = if numbered {
                to.join(format!("a ({} 1)", fl!("copy_noun")))
            } else {
                to.join("a")
            };
            let counts = observed.clone();
            let stop = controller.clone();
            let stop_on = cancel_at.clone();
            let hook = Hook::install(&to, move |path| {
                counts.lock().unwrap().push(path.to_owned());
                if path == stop_on {
                    stop.cancel();
                }
            });
            let result = move_job(paths.to_vec(), to.clone(), controller.clone()).await;
            assert!(result.is_err() && controller.is_cancelled());
            assert_eq!(*observed.lock().unwrap(), [cancel_at]);
            assert_eq!(fs::read_dir(&to).unwrap().count(), usize::from(!numbered));
            for (path, content) in paths.iter().zip(["x", "y", "z"]) {
                assert_eq!(fs::read_to_string(path).unwrap(), content);
            }
            drop(hook);
            move_job(paths.to_vec(), to.clone(), Controller::default())
                .await
                .unwrap();
            let mut contents: Vec<_> = fs::read_dir(&to)
                .unwrap()
                .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
                .collect();
            contents.sort();
            assert_eq!(contents, ["x", "y", "z"]);
            assert!(
                paths
                    .iter()
                    .skip(usize::from(!numbered))
                    .all(|path| !path.exists())
            );
        }
    }

    #[test(compio::test)]
    async fn numbered_lookup_error_preserves_the_occupied_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let [x, y] = ["x", "y"].map(|name| {
            let dir = tmp.path().join(name);
            fs::create_dir(&dir).unwrap();
            let from = dir.join("a");
            fs::write(&from, name).unwrap();
            from
        });
        let copy = fl!("copy_noun");
        let occupied = dest.join(format!("a ({copy} 1)"));
        fs::write(dest.join("a"), "old").unwrap();
        fs::write(&occupied, "keep").unwrap();
        let fired = Arc::new(AtomicBool::new(false));
        let reported = fired.clone();
        let _fault = Hook::fallible(&occupied, move |_| {
            if reported.swap(true, Ordering::Relaxed) {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
        });
        let result = move_job(
            vec![x.clone(), y.clone()],
            dest.clone(),
            Controller::default(),
        )
        .await;
        assert!(fired.load(Ordering::Relaxed));
        let error = result.unwrap_err().to_string();
        assert!(error.contains(&occupied.display().to_string()), "{error}");
        assert_eq!(fs::read(dest.join("a")).unwrap(), b"old");
        assert_eq!(fs::read(&occupied).unwrap(), b"keep");
        assert_eq!(fs::read(&x).unwrap(), b"x");
        assert_eq!(fs::read(&y).unwrap(), b"y");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 2);

        let (tx, mut messages) = mpsc::channel(1);
        let operation = Operation::Move {
            paths: vec![x.clone(), y.clone()],
            to: dest.clone(),
            cross_device_copy: false,
            verify: false,
        };
        let run = async move {
            operation
                .perform(
                    &Arc::new(tokio::sync::Mutex::new(tx)),
                    Controller::default(),
                )
                .await
        };
        let answer = async {
            let Some(Message::DialogPush(DialogPage::Replace { tx, .. }, _)) =
                messages.next().await
            else {
                panic!("retry must ask about the original a");
            };
            tx.send(ReplaceResult::Replace(true)).await.unwrap();
            assert!(
                messages.next().await.is_none(),
                "only the original a needs replacement"
            );
        };
        let (result, ()) = cosmic::iced::futures::join!(run, answer);
        result.unwrap();
        assert_eq!(fs::read(dest.join("a")).unwrap(), b"x");
        assert_eq!(fs::read(occupied).unwrap(), b"keep");
        assert_eq!(fs::read(dest.join(format!("a ({copy} 2)"))).unwrap(), b"y");
        assert!(!x.exists() && !y.exists());
    }

    #[test(compio::test)]
    async fn reservations_count_later_exact_plain_names() {
        let temp = tempfile::tempdir().unwrap();
        let copy = fl!("copy_noun");
        let plain = temp.path().join(format!("z/a ({copy} 1)"));
        let directory = temp.path().join("dest");
        let mut destinations = MoveDestinations::default();
        let pairs = destinations
            .plan(
                vec![
                    temp.path().join("x/a"),
                    temp.path().join("y/a"),
                    plain.clone(),
                ],
                &directory,
                &Controller::default(),
            )
            .await
            .unwrap();
        assert_eq!(pairs[0].1, directory.join("a"));
        assert_eq!(pairs[1].1, directory.join(format!("a ({copy} 2)")));
        assert_eq!(pairs[2].1, directory.join(plain.file_name().unwrap()));
    }

    #[test]
    fn alias_of_a_delivered_entry_is_protected_without_its_original_spelling() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("a");
        let alias = temp.path().join("alias");
        fs::write(&original, "delivered").unwrap();
        std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
        let mut destinations = MoveDestinations::default();
        destinations.record_delivered(&original, probe(&original).ok().and_then(entry_id));
        let alias = alias.join("a");
        assert!(destinations.contains_delivered(&alias, probe(&alias).ok().and_then(entry_id)));

        let other = temp.path().join("other");
        fs::hard_link(&original, &other).unwrap();
        assert!(!destinations.contains_delivered(&other, probe(&other).ok().and_then(entry_id)));
    }

    #[test(compio::test)]
    async fn fat_independent_rename_runs_after_cross_device_failure_or_skip() {
        for skip in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let [x, y, to] = ["x", "y", "to"].map(|dir| temp.path().join(dir));
            for directory in [&x, &y, &to] {
                fs::create_dir(directory).unwrap();
            }
            let (x, y) = (x.join("a"), y.join("a"));
            fs::write(&x, "from x").unwrap();
            fs::write(&y, "from y").unwrap();
            if skip {
                fs::write(to.join("a"), "old").unwrap();
            }
            let mut destinations = MoveDestinations::default();
            let controller = Controller::default();
            let pairs = destinations
                .plan(vec![x.clone(), y.clone()], &to, &controller)
                .await
                .unwrap();
            let numbered = pairs[1].1.clone();
            let (renamed, pending) = rename_move_items(
                pairs,
                &mut destinations,
                &mut crate::operation::OperationSelection::default(),
                &controller,
                async |from, to| {
                    if from == x {
                        Err(io::Error::from_raw_os_error(libc::EXDEV))
                    } else {
                        compio::fs::rename(from, to).await
                    }
                },
            )
            .await
            .unwrap();
            assert_eq!(renamed, 1);
            assert_eq!(pending, [(x.clone(), to.join("a"))]);
            let mut context = Context::new(controller)
                .with_move_destinations(destinations)
                .on_replace(move |_, _| {
                    assert!(skip, "only an original destination may cause a conflict");
                    Box::pin(async { ReplaceResult::Skip(false) })
                });
            context.before_hard_link =
                Some(Box::new(|_| Err(io::Error::from_raw_os_error(libc::EPERM))));
            let fat = to.clone();
            context.fat_directory = Some(Box::new(move |dir| dir == fat));
            let flow = context
                .recursive_copy_or_move(
                    pending,
                    Method::Move {
                        cross_device_copy: false,
                    },
                )
                .await
                .unwrap();
            assert!(flow == OpFlow::Continue);
            assert_eq!(fs::read(numbered).unwrap(), b"from y");
            assert_eq!(
                fs::read_to_string(to.join("a")).unwrap(),
                if skip { "old" } else { "from x" }
            );
            assert_eq!(x.exists(), skip);
            assert!(!y.exists());
        }
    }

    #[test(compio::test)]
    async fn nested_fat_merge_uses_the_filesystem_at_the_failed_link() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let mount = dest.join("d");
        let first = mount.join("x/d");
        let second = tmp.path().join("y/d");
        for (dir, content) in [
            (&first, "from nested mount"),
            (&second, "from outer filesystem"),
        ] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("f"), content).unwrap();
        }

        let controller = Controller::default();
        let mut destinations = MoveDestinations::default();
        let pairs = destinations
            .plan(vec![first.clone(), second.clone()], &dest, &controller)
            .await
            .unwrap();
        let numbered = pairs[1].1.clone();
        let (renamed, pending) = rename_move_items(
            pairs,
            &mut destinations,
            &mut crate::operation::OperationSelection::default(),
            &controller,
            async |from, to| compio::fs::rename(from, to).await,
        )
        .await
        .unwrap();
        assert_eq!(renamed, 1);
        assert_eq!(pending, [(first.clone(), mount.clone())]);

        let mut context = Context::new(controller)
            .with_renamed(renamed)
            .with_move_destinations(destinations)
            .on_replace(|_, _| panic!("no existing file conflicts"));
        let frozen_link = mount.join("f");
        context.before_hard_link = Some(Box::new(move |link| {
            assert_eq!(link, frozen_link);
            Err(io::Error::from_raw_os_error(libc::EPERM))
        }));
        let fat = mount.clone();
        context.fat_directory = Some(Box::new(move |dir| dir == fat));
        let flow = context
            .recursive_copy_or_move(
                pending,
                Method::Move {
                    cross_device_copy: false,
                },
            )
            .await
            .unwrap();
        assert!(flow == OpFlow::Continue);
        assert_eq!(fs::read(mount.join("f")).unwrap(), b"from nested mount");
        assert_eq!(
            fs::read(numbered.join("f")).unwrap(),
            b"from outer filesystem"
        );
        assert!(!first.exists() && !second.exists());
    }
}
