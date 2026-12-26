// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::spawn_detached::spawn_detached;
use crate::{fl, mime_app};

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

impl ContextActionPreset {
    /// Whether a command holds one of these field codes.
    fn uses(&self, codes: &[char]) -> bool {
        self.steps.iter().any(|step| {
            let mut chars = step.chars();
            while let Some(char) = chars.next() {
                if char == '%' && chars.next().is_some_and(|code| codes.contains(&code)) {
                    return true;
                }
            }
            false
        })
    }

    /// Whether the commands are given the selected items.
    pub fn uses_items(&self) -> bool {
        self.uses(&['f', 'F', 'u', 'U'])
    }

    /// Whether this can run on a selection of `selected` items, `selected_dir` of them
    /// folders. `in_folder` tells whether there is a current folder.
    pub fn matches_selection(&self, selected: usize, selected_dir: usize, in_folder: bool) -> bool {
        if !in_folder && self.uses(&['d']) {
            return false;
        }

        match self.selection {
            ContextActionSelection::Any if selected == 0 => !self.uses_items(),
            _ if selected == 0 => false,
            ContextActionSelection::Any => true,
            ContextActionSelection::Files => selected_dir == 0,
            ContextActionSelection::Folders => selected_dir == selected,
        }
    }

    /// Starts the commands in `folder`, detached from Astrofarer. The error is a message for
    /// the user.
    pub fn run(&self, paths: &[PathBuf], folder: Option<&Path>) -> Result<(), String> {
        if self.steps.is_empty() {
            return Err(fl!("context-action-no-steps", name = self.name.as_str()));
        }

        for step in &self.steps {
            let commands = mime_app::exec_to_command(step, &self.name, None, paths, folder)
                .ok_or_else(|| {
                    fl!(
                        "context-action-invalid-step",
                        name = self.name.as_str(),
                        step = step.as_str()
                    )
                })?;

            for mut command in commands {
                if let Some(folder) = folder {
                    command.current_dir(folder);
                }
                spawn_detached(&mut command).map_err(|err| {
                    fl!(
                        "context-action-failed",
                        name = self.name.as_str(),
                        program = command.get_program().to_string_lossy(),
                        error = err.to_string()
                    )
                })?;
            }
        }
        Ok(())
    }
}
