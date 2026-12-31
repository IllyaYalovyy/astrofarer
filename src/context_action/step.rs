// SPDX-License-Identifier: GPL-3.0-only

//! A step of a tool, read once: whether it can be run, what it needs and what it starts all
//! follow from this reading.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Why a step is not run. The placeholders are as written.
#[derive(Debug)]
pub enum Refusal {
    Quotes,
    Unknown(String),
    /// A placeholder for all items that is a part of a word, or the program
    ListNotAlone(String),
    /// A placeholder for all items in a step that names the items a second time
    ItemsTwice(String),
}

enum Part {
    Text(String),
    /// `%f`, `%u`
    Item,
    /// `%d`
    Folder,
    /// `%c`
    ToolName,
}

enum Word {
    Joined(Vec<Part>),
    /// `%F`, `%U`: an argument for each item
    AllItems,
}

/// The program and its arguments, with their placeholders.
pub struct Step(Vec<Word>);

impl Step {
    pub fn parse(step: &str) -> Result<Self, Refusal> {
        let words = shlex::split(step)
            .filter(|words| !words.is_empty())
            .ok_or(Refusal::Quotes)?;

        let mut parsed = Vec::with_capacity(words.len());
        let mut item_names = 0;
        let mut list = None;
        for (index, word) in words.into_iter().enumerate() {
            if index > 0 && (word == "%F" || word == "%U") {
                item_names += 1;
                list = Some(word);
                parsed.push(Word::AllItems);
                continue;
            }

            let mut parts = Vec::new();
            let mut text = String::new();
            let mut chars = word.chars();
            while let Some(char) = chars.next() {
                if char != '%' {
                    text.push(char);
                    continue;
                }
                let part = match chars.next() {
                    Some('%') => {
                        text.push('%');
                        continue;
                    }
                    Some('f' | 'u') => {
                        item_names += 1;
                        Part::Item
                    }
                    Some('d') => Part::Folder,
                    Some('c') => Part::ToolName,
                    Some(code @ ('F' | 'U')) => {
                        return Err(Refusal::ListNotAlone(format!("%{code}")));
                    }
                    other => {
                        let other = other.filter(|code| !code.is_whitespace());
                        let placeholder = std::iter::once('%').chain(other).collect();
                        return Err(Refusal::Unknown(placeholder));
                    }
                };
                parts.push(Part::Text(std::mem::take(&mut text)));
                parts.push(part);
            }
            parts.push(Part::Text(text));
            parsed.push(Word::Joined(parts));
        }

        match list {
            Some(placeholder) if item_names > 1 => Err(Refusal::ItemsTwice(placeholder)),
            _ => Ok(Self(parsed)),
        }
    }

    fn parts(&self) -> impl Iterator<Item = &Part> {
        self.0.iter().flat_map(|word| match word {
            Word::Joined(parts) => parts.as_slice(),
            Word::AllItems => &[],
        })
    }

    /// Whether the command is started once for each item.
    fn runs_for_each(&self) -> bool {
        self.parts().any(|part| matches!(part, Part::Item))
    }

    pub fn uses_items(&self) -> bool {
        self.runs_for_each() || self.0.iter().any(|word| matches!(word, Word::AllItems))
    }

    pub fn uses_folder(&self) -> bool {
        self.parts().any(|part| matches!(part, Part::Folder))
    }

    /// The commands to start. `folder` stands for `%d`.
    pub fn commands(
        &self,
        tool_name: &str,
        paths: &[PathBuf],
        folder: Option<&Path>,
    ) -> Vec<Command> {
        let items: Vec<Option<&Path>> = if self.runs_for_each() {
            paths.iter().map(|path| Some(path.as_path())).collect()
        } else {
            vec![None]
        };
        items
            .into_iter()
            .map(|item| {
                let mut words = Vec::with_capacity(self.0.len());
                for word in &self.0 {
                    match word {
                        Word::AllItems => words.extend(paths.iter().map(OsString::from)),
                        Word::Joined(parts) => words.push(
                            parts
                                .iter()
                                .map(|part| match part {
                                    Part::Text(text) => OsStr::new(text),
                                    Part::Item => item.map_or(OsStr::new(""), Path::as_os_str),
                                    Part::Folder => folder.map_or(OsStr::new(""), Path::as_os_str),
                                    Part::ToolName => OsStr::new(tool_name),
                                })
                                .collect::<OsString>(),
                        ),
                    }
                }
                // The first word is never `AllItems`, so there is always a program
                let mut command = Command::new(&words[0]);
                command.args(&words[1..]);
                command
            })
            .collect()
    }
}
