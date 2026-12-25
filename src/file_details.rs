//! What a file says about itself, for the details pane: when and with what a photo was taken,
//! how long a video is, who wrote a document.
//!
//! Images, audio, office documents and e-books are read in this process. Videos and PDFs need
//! `ffprobe` and `pdfinfo`, which are asked when installed. Files may come from anywhere, so
//! everything here is limited in size or time.

use jiff::civil::DateTime;
use jiff::{Timestamp, tz::TimeZone};
use mime_guess::Mime;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::fl;
use crate::format_time::format_civil;

mod document;
mod image;
mod media;

/// How long a helper program may take before it is stopped.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a running helper is checked for exit.
const HELPER_POLL: Duration = Duration::from_millis(10);
/// The most bytes read of a helper's answer.
const MAX_HELPER_OUTPUT: u64 = 1 << 20;
/// The most characters shown of one value.
const MAX_VALUE_CHARS: usize = 300;

/// One thing a file can say about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Album,
    AlbumArtist,
    Altitude,
    Application,
    Artist,
    Audio,
    Author,
    BitRate,
    Camera,
    ColorDepth,
    Composer,
    Container,
    Copyright,
    Created,
    Description,
    Dimensions,
    Disc,
    Duration,
    Edited,
    EditedBy,
    Exposure,
    FocalLength,
    FrameRate,
    Genre,
    Keywords,
    Language,
    Lens,
    Location,
    PageSize,
    Pages,
    PdfVersion,
    Producer,
    Published,
    Publisher,
    Sheets,
    Slides,
    Software,
    Subject,
    Subtitles,
    Taken,
    Title,
    Track,
    Video,
    Words,
}

impl Field {
    /// The line of the details pane that shows `value`.
    fn line(self, value: &str) -> String {
        match self {
            Self::Album => fl!("detail-album", value = value),
            Self::AlbumArtist => fl!("detail-album-artist", value = value),
            Self::Altitude => fl!("detail-altitude", value = value),
            Self::Application => fl!("detail-application", value = value),
            Self::Artist => fl!("detail-artist", value = value),
            Self::Audio => fl!("detail-audio", value = value),
            Self::Author => fl!("detail-author", value = value),
            Self::BitRate => fl!("detail-bit-rate", value = value),
            Self::Camera => fl!("detail-camera", value = value),
            Self::ColorDepth => fl!("detail-color-depth", value = value),
            Self::Composer => fl!("detail-composer", value = value),
            Self::Container => fl!("detail-container", value = value),
            Self::Copyright => fl!("detail-copyright", value = value),
            Self::Created => fl!("detail-created", value = value),
            Self::Description => fl!("detail-description", value = value),
            Self::Dimensions => fl!("detail-dimensions", value = value),
            Self::Disc => fl!("detail-disc", value = value),
            Self::Duration => fl!("detail-duration", value = value),
            Self::Edited => fl!("detail-edited", value = value),
            Self::EditedBy => fl!("detail-edited-by", value = value),
            Self::Exposure => fl!("detail-exposure", value = value),
            Self::FocalLength => fl!("detail-focal-length", value = value),
            Self::FrameRate => fl!("detail-frame-rate", value = value),
            Self::Genre => fl!("detail-genre", value = value),
            Self::Keywords => fl!("detail-keywords", value = value),
            Self::Language => fl!("detail-language", value = value),
            Self::Lens => fl!("detail-lens", value = value),
            Self::Location => fl!("detail-location", value = value),
            Self::PageSize => fl!("detail-page-size", value = value),
            Self::Pages => fl!("detail-pages", value = value),
            Self::PdfVersion => fl!("detail-pdf-version", value = value),
            Self::Producer => fl!("detail-producer", value = value),
            Self::Published => fl!("detail-published", value = value),
            Self::Publisher => fl!("detail-publisher", value = value),
            Self::Sheets => fl!("detail-sheets", value = value),
            Self::Slides => fl!("detail-slides", value = value),
            Self::Software => fl!("detail-software", value = value),
            Self::Subject => fl!("detail-subject", value = value),
            Self::Subtitles => fl!("detail-subtitles", value = value),
            Self::Taken => fl!("detail-taken", value = value),
            Self::Title => fl!("detail-title", value = value),
            Self::Track => fl!("detail-track", value = value),
            Self::Video => fl!("detail-video", value = value),
            Self::Words => fl!("detail-words", value = value),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    /// Formatted when shown, as the user can change the format.
    Time(DateTime),
}

/// What was found in one file, in the order to show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileDetails {
    rows: Vec<(Field, Value)>,
    /// A program that would have told more, had it been installed.
    missing_program: Option<&'static str>,
}

impl FileDetails {
    /// Reads the file at `path`, which can take seconds. Finds nothing in files of other kinds.
    pub(crate) fn read(path: &Path, mime: &Mime) -> Self {
        let mut details = Self::default();
        let Some(kind) = Kind::of(mime) else {
            return details;
        };
        // Opening a pipe would wait for its writer
        if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
            return details;
        }
        match kind {
            Kind::Image => image::read(path, &mut details),
            Kind::Audio => media::read_audio(path, &mut details),
            Kind::Video => media::read_video(path, &mut details),
            Kind::Pdf => document::read_pdf(path, &mut details),
            Kind::Office => document::read_office(path, &mut details),
            Kind::OpenDocument => document::read_open_document(path, &mut details),
            Kind::Epub => document::read_epub(path, &mut details),
        }
        details
    }

    /// Whether [`Self::read`] looks into files of this type.
    pub(crate) fn supports(mime: &Mime) -> bool {
        Kind::of(mime).is_some()
    }

    /// The lines to show.
    pub(crate) fn lines(&self, military_time: bool) -> Vec<String> {
        let mut lines: Vec<_> = self
            .rows
            .iter()
            .map(|(field, value)| match value {
                Value::Text(text) => field.line(text),
                Value::Time(time) => field.line(&format_civil(*time, military_time)),
            })
            .collect();
        if let Some(program) = self.missing_program {
            lines.push(fl!("detail-missing-program", program = program));
        }
        lines
    }

    /// Adds a text, unless nothing is left of it once white space is tidied.
    fn text(&mut self, field: Field, text: impl AsRef<str>) {
        let words = text
            .as_ref()
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if words.is_empty() {
            return;
        }
        let text = match words.char_indices().nth(MAX_VALUE_CHARS) {
            Some((end, _)) => format!("{}…", &words[..end]),
            None => words,
        };
        self.rows.push((field, Value::Text(text)));
    }

    /// Adds a text that may be missing.
    fn text_opt(&mut self, field: Field, text: Option<impl AsRef<str>>) {
        if let Some(text) = text {
            self.text(field, text);
        }
    }

    /// Adds a time in ISO 8601 format, or the text as it is if it is only part of one.
    fn time(&mut self, field: Field, text: &str) {
        match parse_time(text.trim()) {
            Some(time) => self.rows.push((field, Value::Time(time))),
            None => self.text(field, text),
        }
    }

    fn dimensions(&mut self, width: u64, height: u64) {
        self.text(Field::Dimensions, format!("{width} × {height}"));
    }

    fn has(&self, field: Field) -> bool {
        self.rows.iter().any(|(other, _)| *other == field)
    }
}

/// The kinds of files that can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Image,
    Audio,
    Video,
    Pdf,
    Office,
    OpenDocument,
    Epub,
}

impl Kind {
    fn of(mime: &Mime) -> Option<Self> {
        let name = mime.essence_str();
        Some(match name {
            "application/pdf" => Self::Pdf,
            "application/epub+zip" => Self::Epub,
            "application/ogg" => Self::Audio,
            "application/mxf" | "application/vnd.rn-realmedia" => Self::Video,
            // Playlists name other files
            _ if name.ends_with("mpegurl") || name.ends_with("scpls") => return None,
            _ if name.starts_with("application/vnd.openxmlformats-officedocument.")
                || name.starts_with("application/vnd.ms-") && name.contains("macroenabled") =>
            {
                Self::Office
            }
            _ if name.starts_with("application/vnd.oasis.opendocument.") => Self::OpenDocument,
            _ => match mime.type_().as_str() {
                "image" => Self::Image,
                "audio" => Self::Audio,
                "video" => Self::Video,
                _ => return None,
            },
        })
    }
}

/// The local time of an ISO 8601 `text` with a date and a time.
fn parse_time(text: &str) -> Option<DateTime> {
    if !text.contains('T') {
        return None;
    }
    match text.parse::<Timestamp>() {
        Ok(time) => Some(time.to_zoned(TimeZone::system()).datetime()),
        Err(_) => text.parse().ok(),
    }
}

/// Runs `command` and returns what it printed and whether it succeeded. `None` if it could not
/// be run or took longer than `timeout`.
fn run_helper(command: &mut Command, timeout: Duration) -> Option<(Vec<u8>, bool)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .inspect_err(|err| log::warn!("failed to run {:?}: {err}", command.get_program()))
        .ok()?;
    let stdout = child.stdout.take()?;
    // Read meanwhile, as a full pipe would stop the helper
    let reader = thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stdout.take(MAX_HELPER_OUTPUT).read_to_end(&mut output);
        output
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < timeout => thread::sleep(HELPER_POLL),
            Ok(None) | Err(_) => {
                log::warn!("stopped {:?} after {timeout:?}", command.get_program());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let output = reader.join().ok()?;
    Some((output, status?.success()))
}

#[cfg(test)]
mod tests;
