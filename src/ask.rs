//! Questions to drives. A network share that has stopped answering holds whoever asks for as long
//! as it is silent, so the window's thread asks none: it draws what it was told last.

use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};

/// Runs `question` on a thread that may wait. `None` if it panicked.
pub(crate) async fn away<T: Send + 'static>(
    question: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(question)
        .await
        .inspect_err(|err| log::warn!("failed to ask a drive: {err}"))
        .ok()
}

/// Asks `question` where it may wait, and passes the answer on as a message.
pub(crate) fn ask<T: Send + 'static, M: Send + 'static>(
    question: impl FnOnce() -> T + Send + 'static,
    message: impl Fn(T) -> M + Send + 'static,
) -> cosmic::Task<M> {
    cosmic::Task::future(away(question))
        .and_then(cosmic::Task::done)
        .map(message)
}

/// What a path leads to, links followed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PathKind {
    /// Also a path that was not asked about yet, as most lead to folders
    #[default]
    Folder,
    /// A file or anything else that is not a folder
    File,
    /// Nothing, or nothing that can be asked about
    Missing,
}

impl PathKind {
    /// Asks the drive.
    pub(crate) fn of(path: &Path) -> Self {
        match path.metadata() {
            Ok(metadata) if metadata.is_dir() => Self::Folder,
            Ok(_) => Self::File,
            Err(_) => Self::Missing,
        }
    }

    pub(crate) fn is_folder(self) -> bool {
        self == Self::Folder
    }
}

/// What a drive says about a path.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PathFacts {
    pub(crate) kind: PathKind,
    /// The path without links, if it leads anywhere
    pub(crate) real: Option<PathBuf>,
}

impl PathFacts {
    /// Asks the drive.
    fn of(path: &Path) -> Self {
        Self {
            kind: PathKind::of(path),
            real: path.canonicalize().ok(),
        }
    }
}

/// What the drives said last about some paths.
#[derive(Debug, Default)]
pub(crate) struct KnownPaths {
    facts: FxHashMap<PathBuf, PathFacts>,
    /// The paths being asked about, and whether to ask again after that
    asking: FxHashMap<PathBuf, bool>,
}

impl KnownPaths {
    pub(crate) fn kind(&self, path: &Path) -> PathKind {
        self.facts
            .get(path)
            .map_or_else(PathKind::default, |facts| facts.kind)
    }

    /// The path that `path` leads to, if that is known.
    pub(crate) fn real(&self, path: &Path) -> Option<&Path> {
        self.facts.get(path)?.real.as_deref()
    }

    /// Asks about `paths`, each apart so that a silent drive withholds nothing about the others.
    /// The answers go to [`Self::learn`].
    pub(crate) fn look_up<M: Send + 'static>(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        message: impl Fn(PathBuf, PathFacts) -> M + Clone + Send + 'static,
    ) -> cosmic::Task<M> {
        let questions = paths.into_iter().filter_map(|path| {
            if let Some(again) = self.asking.get_mut(&path) {
                *again = true;
                return None;
            }
            self.asking.insert(path.clone(), false);
            let message = message.clone();
            Some(ask(
                move || {
                    let facts = PathFacts::of(&path);
                    (path, facts)
                },
                move |(path, facts)| message(path, facts),
            ))
        });
        cosmic::Task::batch(questions.collect::<Vec<_>>())
    }

    /// Keeps an answer. Returns whether to ask again.
    pub(crate) fn learn(&mut self, path: PathBuf, facts: PathFacts) -> bool {
        let again = self.asking.remove(&path).unwrap_or_default();
        self.facts.insert(path, facts);
        again
    }
}

/// Runs `task` to its end and returns the messages for the app that it sent.
#[cfg(test)]
pub(crate) fn messages_of<M: Send + 'static>(task: cosmic::app::Task<M>) -> Vec<M> {
    use cosmic::iced::futures::StreamExt;
    use cosmic::iced::runtime::{Action, task::into_stream};

    let Some(actions) = into_stream(task) else {
        return Vec::new();
    };
    let messages = actions.filter_map(async |action| match action {
        Action::Output(cosmic::Action::App(message)) => Some(message),
        _ => None,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(async {
            let timeout = std::time::Duration::from_secs(20);
            tokio::time::timeout(timeout, messages.collect()).await
        })
        .expect("the task ends")
}
