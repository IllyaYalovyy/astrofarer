// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::time::Duration;

use cosmic::iced::futures::{Stream, stream};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::fl;
use crate::item::shown_name;
use crate::operation::{NAMES_IN_MESSAGE, quoted_names};
use crate::spawn_detached::spawn_in_own_session;

mod step;
use step::{Refusal, Step};

/// How long to wait for further failures after one. A tool runs for all selected files at once,
/// and one message is to name all those it failed for.
const GATHER_FAILURES: Duration = Duration::from_millis(500);

/// A command of a tool that ended with an error.
#[derive(Debug)]
pub struct ToolFailure {
    /// The name of the item it ran for, if it was given just one
    item: Option<String>,
    reason: String,
}

impl ToolFailure {
    fn new(program: &str, item: Option<String>, status: ExitStatus) -> Option<Self> {
        if status.success() {
            return None;
        }
        let reason = match status.signal() {
            Some(signal) => fl!(
                "context-action-stopped",
                program = program,
                signal = signal.to_string()
            ),
            None => fl!(
                "context-action-exit-code",
                program = program,
                code = status.code().unwrap_or_default().to_string()
            ),
        };
        Some(Self { item, reason })
    }
}

/// Waits for `child` on a thread of its own and tells `failures` if it ends with an error.
fn watch(
    mut child: Child,
    program: String,
    item: Option<String>,
    failures: UnboundedSender<ToolFailure>,
) {
    let watcher = std::thread::Builder::new()
        .name("tool".into())
        .spawn(move || match child.wait() {
            Ok(status) => {
                if let Some(failure) = ToolFailure::new(&program, item, status) {
                    let _ = failures.send(failure);
                }
            }
            Err(err) => log::warn!("failed to wait for {program}: {err}"),
        });
    if let Err(err) = watcher {
        log::warn!("failed to watch a tool: {err}");
    }
}

/// The messages for the user about the tool called `name`, until all its commands have ended.
pub fn failure_messages(
    name: String,
    failures: UnboundedReceiver<ToolFailure>,
) -> impl Stream<Item = Vec<String>> {
    stream::unfold((name, failures), |(name, mut failures)| async move {
        let mut failed = vec![failures.recv().await?];
        tokio::time::sleep(GATHER_FAILURES).await;
        while let Ok(failure) = failures.try_recv() {
            failed.push(failure);
        }
        Some((describe(&name, failed), (name, failures)))
    })
}

/// One message for each reason, naming the items.
fn describe(name: &str, failures: Vec<ToolFailure>) -> Vec<String> {
    let mut reasons: Vec<(String, Vec<String>)> = Vec::new();
    for ToolFailure { item, reason } in failures {
        let known = reasons
            .iter_mut()
            .find(|(known, items)| *known == reason && items.is_empty() == item.is_none());
        match known {
            Some((_, items)) => items.extend(item),
            None => reasons.push((reason, item.into_iter().collect())),
        }
    }
    reasons
        .into_iter()
        .map(|(reason, items)| {
            if items.is_empty() {
                fl!("context-action-ended", name = name, reason = reason)
            } else {
                fl!(
                    "context-action-ended-for",
                    name = name,
                    items = quoted_names(&items, NAMES_IN_MESSAGE),
                    reason = reason
                )
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum ContextActionSelection {
    #[default]
    #[serde(alias = "any")]
    Any,
    #[serde(alias = "files")]
    Files,
    #[serde(alias = "folders")]
    Folders,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ContextActionPreset {
    pub name: String,
    pub confirm: bool,
    pub selection: ContextActionSelection,
    pub steps: Vec<String>,
}

/// `text` with line breaks, so that no line is wider than `columns` Latin letters. A long word is
/// broken anywhere.
pub fn with_line_breaks(text: &str, columns: usize) -> String {
    // Chinese, Japanese and Korean letters take the room of two
    let width_of = |char: char| if char < '\u{1100}' { 1 } else { 2 };
    let mut lines = String::new();
    let mut used = 0;
    for word in text.split_inclusive(' ') {
        let width: usize = word.trim_end().chars().map(width_of).sum();
        if used > 0 && used + width > columns {
            lines.push('\n');
            used = 0;
        }
        for char in word.chars() {
            if used + width_of(char) > columns && char != ' ' {
                lines.push('\n');
                used = 0;
            }
            lines.push(char);
            used += width_of(char);
        }
    }
    lines
}

impl ContextActionPreset {
    /// The steps as they are run, or a message for the user why one of them cannot be.
    fn parse(&self) -> Result<Vec<Step>, String> {
        let name = self.name.as_str();
        if self.steps.is_empty() {
            return Err(fl!("context-action-no-steps", name = name));
        }
        self.steps
            .iter()
            .map(|step| {
                let step = step.as_str();
                Step::parse(step).map_err(|refusal| match refusal {
                    Refusal::Quotes => {
                        fl!("context-action-invalid-step", name = name, step = step)
                    }
                    Refusal::Unknown(placeholder) => fl!(
                        "context-action-unknown-placeholder",
                        name = name,
                        placeholder = placeholder,
                        step = step
                    ),
                    Refusal::ListNotAlone(placeholder) => fl!(
                        "context-action-list-placeholder",
                        name = name,
                        placeholder = placeholder,
                        step = step
                    ),
                    Refusal::ItemsTwice(placeholder) => fl!(
                        "context-action-items-twice",
                        name = name,
                        placeholder = placeholder,
                        step = step
                    ),
                })
            })
            .collect()
    }

    /// Whether every step can be run as written. The error is a message for the user.
    pub fn check(&self) -> Result<(), String> {
        self.parse().map(drop)
    }

    /// Whether the commands are given the selected items.
    pub fn uses_items(&self) -> bool {
        self.parse()
            .is_ok_and(|steps| steps.iter().any(Step::uses_items))
    }

    /// Whether this can be chosen for a selection of `selected` items, `selected_dir` of them
    /// folders. `in_folder` tells whether there is a current folder. A tool that will be refused
    /// needs neither items nor a folder, so that choosing it tells why.
    pub fn matches_selection(&self, selected: usize, selected_dir: usize, in_folder: bool) -> bool {
        let steps = self.parse().unwrap_or_default();
        if !in_folder && steps.iter().any(Step::uses_folder) {
            return false;
        }

        match self.selection {
            ContextActionSelection::Any if selected == 0 => !steps.iter().any(Step::uses_items),
            _ if selected == 0 => false,
            ContextActionSelection::Any => true,
            ContextActionSelection::Files => selected_dir == 0,
            ContextActionSelection::Folders => selected_dir == selected,
        }
    }

    /// Starts the commands in `folder`, so that they go on after Astrofarer has ended. The error is
    /// a message for the user. Commands that end with an error later are sent to `failures`, also
    /// when another one could not be started.
    pub fn run(
        &self,
        paths: &[PathBuf],
        folder: Option<&Path>,
        failures: &UnboundedSender<ToolFailure>,
    ) -> Result<(), String> {
        // All steps are read first, so that none has run when a later one is refused
        for step in self.parse()? {
            let commands = step.commands(&self.name, paths, folder);
            let one_each = commands.len() == paths.len() && step.uses_items();
            for (index, mut command) in commands.into_iter().enumerate() {
                if let Some(folder) = folder {
                    command.current_dir(folder);
                }
                let program = command.get_program().to_string_lossy().into_owned();
                let child = spawn_in_own_session(&mut command).map_err(|err| {
                    fl!(
                        "context-action-failed",
                        name = self.name.as_str(),
                        program = program.as_str(),
                        error = err.to_string()
                    )
                })?;
                let item = one_each.then(|| shown_name(&paths[index]));
                watch(child, program, item, failures.clone());
            }
        }
        Ok(())
    }
}
