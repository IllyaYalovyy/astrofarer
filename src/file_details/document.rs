//! PDFs, which `pdfinfo` describes, and documents that are ZIP archives with their
//! properties in XML files.

use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::Command;

use super::{Field, FileDetails, HELPER_TIMEOUT, run_helper};
use crate::scan::find_program;

/// Poppler's program that describes PDFs, from poppler-utils.
const PDFINFO: &str = "pdfinfo";
/// The most bytes unpacked from one file of a document.
const MAX_PART: u64 = 4 << 20;

pub(super) fn read_pdf(path: &Path, details: &mut FileDetails) {
    let Some(pdfinfo) = find_program(PDFINFO) else {
        details.missing_program = Some(PDFINFO);
        return;
    };
    // A relative path starting with `-` would be read as an option
    let Ok(path) = std::path::absolute(path) else {
        return;
    };
    let mut command = Command::new(pdfinfo);
    command.args(["-isodates", "-enc", "UTF-8"]).arg(path);
    if let Some((answer, true)) = run_helper(&mut command, HELPER_TIMEOUT) {
        read_pdf_info(&String::from_utf8_lossy(&answer), details);
    }
}

/// Adds what `answer`, the lines that `pdfinfo` printed, says.
pub(super) fn read_pdf_info(answer: &str, details: &mut FileDetails) {
    let value = |name: &str| {
        answer
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.trim())
    };
    details.text_opt(Field::Title, value("Title"));
    details.text_opt(Field::Author, value("Author"));
    details.text_opt(Field::Subject, value("Subject"));
    details.text_opt(Field::Keywords, value("Keywords"));
    details.text_opt(Field::Pages, value("Pages"));
    details.text_opt(Field::PageSize, value("Page size").map(page_size));
    if let Some(time) = value("CreationDate") {
        details.time(Field::Created, time);
    }
    if let Some(time) = value("ModDate") {
        details.time(Field::Edited, time);
    }
    details.text_opt(Field::Application, value("Creator"));
    details.text_opt(Field::Producer, value("Producer"));
    details.text_opt(Field::PdfVersion, value("PDF version"));
}

/// A size such as `595 x 842 pts (A4)` in millimetres.
fn page_size(points: &str) -> String {
    let millimetres = || {
        let (size, name) = points.split_once(" pts")?;
        let (width, height) = size.split_once(" x ")?;
        let convert =
            |points: &str| Some((points.trim().parse::<f64>().ok()? * 25.4 / 72.0).round());
        let (width, height) = (convert(width)?, convert(height)?);
        Some(format!("{width} × {height} mm{name}"))
    };
    millimetres().unwrap_or_else(|| points.to_string())
}

/// Word, Excel and PowerPoint files.
pub(super) fn read_office(path: &Path, details: &mut FileDetails) {
    let Some(mut archive) = Archive::open(path) else {
        return;
    };
    let core = archive.elements("docProps/core.xml");
    details.text_opt(Field::Title, text(&core, "title"));
    details.text_opt(Field::Author, text(&core, "creator"));
    details.text_opt(Field::Subject, text(&core, "subject"));
    details.text_opt(Field::Keywords, text(&core, "keywords"));
    details.text_opt(Field::Description, text(&core, "description"));

    let app = archive.elements("docProps/app.xml");
    details.text_opt(Field::Pages, text(&app, "Pages"));
    details.text_opt(
        Field::Words,
        text(&app, "Words").filter(|_| details.has(Field::Pages)),
    );
    details.text_opt(Field::Slides, text(&app, "Slides"));
    let sheets = archive
        .elements("xl/workbook.xml")
        .iter()
        .filter(|element| element.name == "sheet")
        .count();
    if sheets > 0 {
        details.text(Field::Sheets, sheets.to_string());
    }

    if let Some(time) = text(&core, "created") {
        details.time(Field::Created, time);
    }
    if let Some(time) = text(&core, "modified") {
        details.time(Field::Edited, time);
    }
    details.text_opt(Field::EditedBy, text(&core, "lastModifiedBy"));
    details.text_opt(Field::Application, text(&app, "Application"));
}

/// LibreOffice's own formats.
pub(super) fn read_open_document(path: &Path, details: &mut FileDetails) {
    let Some(mut archive) = Archive::open(path) else {
        return;
    };
    let meta = archive.elements("meta.xml");
    details.text_opt(Field::Title, text(&meta, "title"));
    let editor = text(&meta, "creator");
    let author = text(&meta, "initial-creator");
    details.text_opt(Field::Author, author.or(editor));
    details.text_opt(Field::Subject, text(&meta, "subject"));
    details.text(Field::Keywords, texts(&meta, "keyword"));
    details.text_opt(Field::Description, text(&meta, "description"));
    if let Some(statistic) = find(&meta, "document-statistic") {
        // Spreadsheets have no pages, and their count of tables is of sheets
        let words = statistic.attribute("word-count");
        details.text_opt(Field::Pages, statistic.attribute("page-count"));
        details.text_opt(Field::Words, words);
        if statistic.attribute("cell-count").is_some() {
            details.text_opt(Field::Sheets, statistic.attribute("table-count"));
        }
    }
    if let Some(time) = text(&meta, "creation-date") {
        details.time(Field::Created, time);
    }
    if let Some(time) = text(&meta, "date") {
        details.time(Field::Edited, time);
    }
    if author.is_some() {
        details.text_opt(Field::EditedBy, editor);
    }
    details.text_opt(Field::Application, text(&meta, "generator"));
}

pub(super) fn read_epub(path: &Path, details: &mut FileDetails) {
    let Some(mut archive) = Archive::open(path) else {
        return;
    };
    let container = archive.elements("META-INF/container.xml");
    let Some(package) = find(&container, "rootfile").and_then(|file| file.attribute("full-path"))
    else {
        return;
    };
    let package = archive.elements(package);
    details.text_opt(Field::Title, text(&package, "title"));
    details.text(Field::Author, texts(&package, "creator"));
    details.text_opt(Field::Publisher, text(&package, "publisher"));
    if let Some(time) = text(&package, "date") {
        details.time(Field::Published, time);
    }
    details.text(Field::Language, texts(&package, "language"));
    details.text(Field::Subject, texts(&package, "subject"));
}

struct Archive(zip::ZipArchive<BufReader<File>>);

impl Archive {
    fn open(path: &Path) -> Option<Self> {
        zip::ZipArchive::new(BufReader::new(File::open(path).ok()?))
            .inspect_err(|err| log::debug!("failed to open {}: {err}", path.display()))
            .ok()
            .map(Self)
    }

    /// The elements of the XML file `name`; none if it is missing.
    fn elements(&mut self, name: &str) -> Vec<Element> {
        let mut xml = Vec::new();
        match self.0.by_name(name) {
            // What was read before an error is still of use
            Ok(part) => drop(part.take(MAX_PART).read_to_end(&mut xml)),
            Err(_) => return Vec::new(),
        }
        parse(&xml)
    }
}

/// An XML element, by its name without the namespace.
#[derive(Debug, Default)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    /// The text directly inside it.
    text: String,
}

impl Element {
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn find<'a>(elements: &'a [Element], name: &str) -> Option<&'a Element> {
    elements.iter().find(|element| element.name == name)
}

fn text<'a>(elements: &'a [Element], name: &str) -> Option<&'a str> {
    find(elements, name).map(|element| element.text.as_str())
}

/// The texts of all elements called `name`.
fn texts(elements: &[Element], name: &str) -> String {
    elements
        .iter()
        .filter(|element| element.name == name && !element.text.trim().is_empty())
        .map(|element| element.text.trim())
        .collect::<Vec<_>>()
        .join(", ")
}

/// All elements of `xml` in the order they start, up to the first error.
fn parse(xml: &[u8]) -> Vec<Element> {
    let mut reader = Reader::from_reader(xml);
    let mut elements: Vec<Element> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    loop {
        let event = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => return elements,
            Ok(event) => event,
        };
        let mut push = |text: &str| {
            if let Some(&index) = open.last() {
                elements[index].text.push_str(text);
            }
        };
        match &event {
            Event::Text(text) => push(&text.decode().unwrap_or_default()),
            Event::CData(text) => push(&text.decode().unwrap_or_default()),
            Event::GeneralRef(reference) => {
                let named = || match &**reference {
                    b"amp" => Some('&'),
                    b"lt" => Some('<'),
                    b"gt" => Some('>'),
                    b"quot" => Some('"'),
                    b"apos" => Some('\''),
                    _ => None,
                };
                if let Some(c) = reference.resolve_char_ref().ok().flatten().or_else(named) {
                    push(c.encode_utf8(&mut [0; 4]));
                }
            }
            Event::Start(tag) | Event::Empty(tag) => {
                if matches!(event, Event::Start(_)) {
                    open.push(elements.len());
                }
                elements.push(Element {
                    name: String::from_utf8_lossy(tag.local_name().as_ref()).into_owned(),
                    attributes: tag
                        .attributes()
                        .flatten()
                        .filter_map(|attribute| {
                            let name = attribute.key.local_name();
                            let value = attribute.normalized_value(XmlVersion::Implicit1_0).ok()?;
                            Some((
                                String::from_utf8_lossy(name.as_ref()).into_owned(),
                                value.into_owned(),
                            ))
                        })
                        .collect(),
                    text: String::new(),
                });
            }
            Event::End(_) => {
                open.pop();
            }
            _ => {}
        }
    }
}
