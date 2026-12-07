//! Folder contents shown in Details, counted only when the user asks.
//!
//! Results belong to the location: they survive selecting other things and rescans.
//! Leaving the location forgets them, which also stops walks that are still running.

use cosmic::iced::futures::{self, SinkExt};
use cosmic::iced::{Subscription, stream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::{Message, Tab};
use crate::dir_size::calculate_dir_size;
use crate::item::{DirProgress, DirSize, Item};
use crate::operation::Controller;

/// Longest a partial directory size is withheld from the UI.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Tells walks apart, so that late news of an abandoned one is ignored.
static NEXT_WALK: AtomicU64 = AtomicU64::new(0);

/// Forwards a partial size to the UI. A full channel only skips this update;
/// `false` means the receiver is gone and the walk should stop.
pub(super) fn send_dir_progress(
    output: &mut futures::channel::mpsc::Sender<Message>,
    id: u64,
    progress: DirProgress,
) -> bool {
    match output.try_send(Message::DirectorySizeProgress(id, progress)) {
        Ok(()) => true,
        Err(err) => !err.is_disconnected(),
    }
}

fn run_walk((id, path): &(u64, PathBuf)) -> impl futures::Stream<Item = Message> + use<> {
    let (id, path) = (*id, path.clone());
    stream::channel(
        1,
        move |mut output: futures::channel::mpsc::Sender<Message>| async move {
            let mut progress_output = output.clone();
            // Dropping the subscription drops the walk, which stops its threads.
            let result = calculate_dir_size(
                &path,
                Controller::default(),
                PROGRESS_INTERVAL,
                |progress| send_dir_progress(&mut progress_output, id, progress),
            )
            .await;
            let size = match result {
                Ok(total) => DirSize::Directory {
                    counted: total.progress,
                    partial: total.incomplete,
                },
                Err(err) => {
                    log::warn!(
                        "failed to calculate directory size of {}: {err}",
                        path.display()
                    );
                    DirSize::Error(err.to_string())
                }
            };
            if let Err(err) = output.send(Message::DirectorySize(id, size)).await {
                log::warn!(
                    "failed to send directory size for {}: {err}",
                    path.display()
                );
            }
            std::future::pending().await
        },
    )
}

impl Tab {
    /// What was counted of `item`; `None` until the user asks for it.
    pub(crate) fn dir_size(&self, item: &Item) -> Option<&DirSize> {
        self.dir_sizes.get(item.path_opt()?)
    }

    /// Starts counting the folders; ones already being counted carry on.
    pub(super) fn calculate_dir_sizes(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !matches!(self.dir_sizes.get(&path), Some(DirSize::Calculating(..))) {
                let id = NEXT_WALK.fetch_add(1, Ordering::Relaxed);
                let size = DirSize::Calculating(id, DirProgress::default());
                self.dir_sizes.insert(path, size);
            }
        }
    }

    /// Takes news of walk `id`, unless it has finished or was forgotten.
    pub(super) fn update_dir_size(&mut self, id: u64, size: DirSize) {
        if let Some(current) = self
            .dir_sizes
            .values_mut()
            .find(|current| matches!(current, DirSize::Calculating(i, _) if *i == id))
        {
            *current = size;
        }
    }

    /// The walks the user asked for, whatever is selected or shown meanwhile.
    pub(super) fn dir_size_subscriptions(
        &self,
    ) -> impl Iterator<Item = Subscription<Message>> + '_ {
        self.dir_sizes.iter().filter_map(|(path, size)| match size {
            DirSize::Calculating(id, _) => {
                Some(Subscription::run_with((*id, path.clone()), run_walk))
            }
            DirSize::Directory { .. } | DirSize::Error(_) => None,
        })
    }
}
