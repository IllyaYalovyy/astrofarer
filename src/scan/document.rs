//! The text of documents that store it with markup, for searching their contents: EPUB, FB2,
//! Office, OpenDocument, HTML and RTF files. It is read as a stream, as files can be large
//! and may come from anywhere.

use encoding_rs::{Decoder, Encoding, UTF_8, WINDOWS_1252};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most bytes unpacked from one document, as a small file can claim to hold any amount.
const MAX_UNPACKED: u64 = 512 << 20;
/// Bytes of a document looked at for its encoding.
const ENCODING_HINT: usize = 1024;
const CHUNK: usize = 64 * 1024;
/// The deepest nesting followed in an RTF file.
const MAX_GROUPS: usize = 10_000;
const ZIP_MAGIC: &[u8] = b"PK\x03\x04";

/// How a document stores its text.
#[derive(Clone, Copy, Debug)]
pub(super) enum DocumentKind {
    /// A ZIP archive with markup in the files for which this is true.
    Zip(fn(&str) -> bool),
    Markup,
    Rtf,
}

impl DocumentKind {
    /// The kind of the file at `path`, which starts with `head`. `None` if it is none of these.
    pub(super) fn of(path: &Path, head: &[u8]) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if head.starts_with(ZIP_MAGIC) {
            if name.ends_with(".fb2.zip") {
                return Some(Self::Zip(|part| part.ends_with(".fb2")));
            }
            return Some(Self::Zip(match name.rsplit_once('.')?.1 {
                "epub" => |part| {
                    [".xhtml", ".html", ".htm"]
                        .iter()
                        .any(|extension| part.ends_with(extension))
                },
                "docx" | "docm" | "dotx" => {
                    |part| part.starts_with("word/") && is_office_text(part)
                }
                "xlsx" | "xlsm" | "xltx" => |part| {
                    part == "xl/sharedstrings.xml"
                        || part.starts_with("xl/worksheets/") && is_office_text(part)
                },
                "pptx" | "pptm" | "potx" => |part| {
                    (part.starts_with("ppt/slides/") || part.starts_with("ppt/notesslides/"))
                        && is_office_text(part)
                },
                "odt" | "ods" | "odp" | "odg" | "ott" | "ots" | "otp" => {
                    |part| part == "content.xml"
                }
                _ => return None,
            }));
        }
        match name.rsplit_once('.')?.1 {
            "html" | "htm" | "xhtml" | "fb2" => Some(Self::Markup),
            "rtf" if head.starts_with(b"{\\rt") => Some(Self::Rtf),
            _ => None,
        }
    }
}

/// Whether the lowercase path of a part of an Office file can hold text of the document.
fn is_office_text(part: &str) -> bool {
    part.ends_with(".xml")
        && ![
            "styles.xml",
            "settings.xml",
            "fonttable.xml",
            "numbering.xml",
        ]
        .iter()
        .any(|other| part.ends_with(other))
        && !part.contains("/theme/")
}

/// Passes the text of the document `file` to `search`, part by part, until that returns
/// `true` for having found everything. Returns whether it did.
pub(super) fn search_text(
    file: File,
    kind: DocumentKind,
    cancelled: &AtomicBool,
    mut search: impl FnMut(&mut dyn Read) -> io::Result<bool>,
) -> io::Result<bool> {
    let is_part = match kind {
        DocumentKind::Markup => return search(&mut MarkupText::new(file, cancelled)?),
        DocumentKind::Rtf => return search(&mut RtfText::new(BufReader::new(file), cancelled)),
        DocumentKind::Zip(is_part) => is_part,
    };
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).map_err(io::Error::other)?;
    let mut left = MAX_UNPACKED;
    for index in 0..archive.len() {
        if left == 0 || cancelled.load(Ordering::Relaxed) {
            break;
        }
        let part = match archive.by_index(index) {
            Ok(part)
                if part
                    .name()
                    .is_ok_and(|name| is_part(&name.to_ascii_lowercase())) =>
            {
                part
            }
            Ok(_) => continue,
            Err(err) => {
                log::debug!("failed to read part {index} of a document: {err}");
                continue;
            }
        };
        let mut part = part.take(left);
        let found = MarkupText::new(&mut part, cancelled).and_then(|mut text| search(&mut text));
        left = part.limit();
        match found {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(err) => log::debug!("failed to read part {index} of a document: {err}"),
        }
    }
    Ok(false)
}

/// Collects text, with one space for any white space.
#[derive(Default)]
struct TextBuffer {
    text: Vec<u8>,
    /// Bytes of `text` already handed out.
    taken: usize,
    after_space: bool,
}

impl TextBuffer {
    fn push(&mut self, c: char) {
        const SOFT_HYPHEN: char = '\u{ad}';
        if c.is_whitespace() {
            self.space();
        } else if c != SOFT_HYPHEN {
            self.text
                .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            self.after_space = false;
        }
    }

    fn space(&mut self) {
        if !self.after_space {
            self.text.push(b' ');
            self.after_space = true;
        }
    }

    fn is_empty(&self) -> bool {
        self.taken == self.text.len()
    }

    fn take(&mut self, buf: &mut [u8]) -> usize {
        let length = buf.len().min(self.text.len() - self.taken);
        buf[..length].copy_from_slice(&self.text[self.taken..self.taken + length]);
        self.taken += length;
        if self.is_empty() {
            self.text.clear();
            self.taken = 0;
        }
        length
    }
}

enum MarkupState {
    Text,
    /// After `&`, with what followed it.
    Entity(String),
    /// Inside `<…>`, with its start in lowercase and the quote that is open.
    Tag(String, Option<char>),
    /// Inside `<!--…-->`, with the number of `-` just read.
    Comment(usize),
    /// Inside an element without readable text, with the end tag to find and how many of its
    /// characters were just read.
    Hidden(&'static str, usize),
}

/// The text of an HTML or XML file.
struct MarkupText<'a, R> {
    input: R,
    decoder: Decoder,
    /// The start of the file, read to find its encoding.
    head: Vec<u8>,
    state: MarkupState,
    text: TextBuffer,
    ended: bool,
    cancelled: &'a AtomicBool,
}

/// Bytes kept from the start of a tag, enough to tell its name.
const TAG_START: usize = 32;
/// The longest named or numbered entity.
const ENTITY_LENGTH: usize = 10;

impl<'a, R: Read> MarkupText<'a, R> {
    fn new(mut input: R, cancelled: &'a AtomicBool) -> io::Result<Self> {
        let mut head = Vec::new();
        input
            .by_ref()
            .take(ENCODING_HINT as u64)
            .read_to_end(&mut head)?;
        Ok(Self {
            decoder: markup_encoding(&head).new_decoder(),
            input,
            head,
            state: MarkupState::Text,
            text: TextBuffer::default(),
            ended: false,
            cancelled,
        })
    }

    fn push(&mut self, c: char) {
        let state = std::mem::replace(&mut self.state, MarkupState::Text);
        self.state = match state {
            MarkupState::Text => match c {
                '<' => MarkupState::Tag(String::new(), None),
                '&' => MarkupState::Entity(String::new()),
                _ => {
                    self.text.push(c);
                    MarkupState::Text
                }
            },
            MarkupState::Entity(mut name) => {
                if c == ';' {
                    match entity(&name) {
                        Some(c) => self.text.push(c),
                        None => self.push_literally('&', &format!("{name};")),
                    }
                    MarkupState::Text
                } else if (c.is_ascii_alphanumeric() || c == '#') && name.len() < ENTITY_LENGTH {
                    name.push(c);
                    MarkupState::Entity(name)
                } else {
                    self.push_literally('&', &name);
                    return self.push(c);
                }
            }
            MarkupState::Tag(start, None) if start.is_empty() && !is_tag_start(c) => {
                self.text.push('<');
                return self.push(c);
            }
            MarkupState::Tag(start, quote) => match (quote, c) {
                (None, '>') => self.end_tag(&start),
                (None, '"' | '\'') if !start.starts_with('!') => MarkupState::Tag(start, Some(c)),
                (Some(open), _) if open == c => MarkupState::Tag(start, None),
                (Some(_), _) => MarkupState::Tag(start, quote),
                (None, _) => {
                    let mut start = start;
                    if start.len() < TAG_START {
                        start.push(c.to_ascii_lowercase());
                    }
                    if start == "!--" {
                        MarkupState::Comment(0)
                    } else {
                        MarkupState::Tag(start, None)
                    }
                }
            },
            MarkupState::Comment(dashes) => match c {
                '-' => MarkupState::Comment(dashes + 1),
                '>' if dashes >= 2 => MarkupState::Text,
                _ => MarkupState::Comment(0),
            },
            MarkupState::Hidden(end, matched) => {
                let c = c.to_ascii_lowercase();
                let matched = if end[matched..].starts_with(c) {
                    matched + 1
                } else {
                    usize::from(c == '<')
                };
                if matched == end.len() {
                    MarkupState::Tag(end[1..].to_string(), None)
                } else {
                    MarkupState::Hidden(end, matched)
                }
            }
        };
    }

    /// Adds what looked like the start of an entity or a tag until the text ended.
    fn finish(&mut self) {
        match std::mem::replace(&mut self.state, MarkupState::Text) {
            MarkupState::Entity(name) => self.push_literally('&', &name),
            MarkupState::Tag(start, _) if start.is_empty() => self.text.push('<'),
            _ => {}
        }
    }

    fn push_literally(&mut self, first: char, rest: &str) {
        self.text.push(first);
        rest.chars().for_each(|c| self.text.push(c));
    }

    /// Ends the tag that began with `start`, separating the words it separates when shown.
    fn end_tag(&mut self, start: &str) -> MarkupState {
        let name = start.trim_start_matches('/');
        let name = name
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        let local_name = name.rsplit(':').next().unwrap_or(name);
        // `s` is struck-out text in HTML, but spaces in OpenDocument
        if BREAKING_TAGS.contains(&local_name) || name == "text:s" {
            self.text.space();
        }
        match name {
            _ if start.starts_with('/') || start.ends_with('/') => MarkupState::Text,
            "script" => MarkupState::Hidden("</script", 0),
            "style" => MarkupState::Hidden("</style", 0),
            // Pictures in FB2
            "binary" => MarkupState::Hidden("</binary", 0),
            _ => MarkupState::Text,
        }
    }
}

impl<R: Read> Read for MarkupText<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.text.is_empty() && !self.ended {
            // Markup without any text can go on for long
            if self.cancelled.load(Ordering::Relaxed) {
                return Ok(0);
            }
            let mut bytes = std::mem::take(&mut self.head);
            if bytes.is_empty() {
                bytes.resize(CHUNK, 0);
                let read = self.input.read(&mut bytes)?;
                bytes.truncate(read);
                self.ended = read == 0;
            }
            let mut chars = String::with_capacity(
                self.decoder
                    .max_utf8_buffer_length(bytes.len())
                    .unwrap_or_default(),
            );
            let _ = self
                .decoder
                .decode_to_string(&bytes, &mut chars, self.ended);
            for c in chars.chars() {
                self.push(c);
            }
            if self.ended {
                self.finish();
            }
        }
        Ok(self.text.take(buf))
    }
}

fn is_tag_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '/' | '!' | '?')
}

/// Tags of HTML, FB2, Office and OpenDocument, without prefix, that separate words.
const BREAKING_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "br",
    "button",
    "c",
    "caption",
    "cell",
    "cr",
    "dd",
    "div",
    "dt",
    "empty-line",
    "figcaption",
    "figure",
    "footer",
    "h",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "img",
    "li",
    "line-break",
    "main",
    "nav",
    "ol",
    "option",
    "p",
    "pre",
    "row",
    "section",
    "si",
    "subtitle",
    "tab",
    "table",
    "table-cell",
    "tc",
    "td",
    "th",
    "title",
    "tr",
    "ul",
    "v",
];

/// The encoding that the start of an HTML or XML file names, or else UTF-8.
fn markup_encoding(head: &[u8]) -> &'static Encoding {
    if let Some((encoding, _)) = Encoding::for_bom(head) {
        return encoding;
    }
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    ["encoding=", "charset="]
        .iter()
        .find_map(|key| {
            let value = &head[head.find(key)? + key.len()..];
            let value = value.trim_start_matches(['"', '\'', ' ']);
            let end = value
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                .unwrap_or(value.len());
            Encoding::for_label(&value.as_bytes()[..end])
        })
        .unwrap_or(UTF_8)
}

/// The character that `&name;` stands for.
fn entity(name: &str) -> Option<char> {
    /// The names of the characters from U+00A0 to U+00FF.
    const LATIN_1: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not \
        shy reg macr deg plusmn sup2 sup3 acute micro para middot cedil sup1 ordm raquo frac14 \
        frac12 frac34 iquest Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute \
        Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times \
        Oslash Ugrave Uacute Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring \
        aelig ccedil egrave eacute ecirc euml igrave iacute icirc iuml eth ntilde ograve oacute \
        ocirc otilde ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml";
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return code.ok().and_then(char::from_u32);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "hellip" => '…',
        "euro" => '€',
        _ => {
            let position = LATIN_1.split(' ').position(|latin| latin == name)?;
            char::from_u32(0xa0 + u32::try_from(position).ok()?)?
        }
    })
}

/// What applies inside a group `{…}` of an RTF file.
#[derive(Clone, Copy)]
struct RtfGroup {
    /// The group holds no text of the document.
    hidden: bool,
    /// Characters after `\\u` that repeat it for old readers.
    fallback: usize,
}

/// The text of an RTF file.
struct RtfText<'a, R> {
    input: R,
    encoding: &'static Encoding,
    group: RtfGroup,
    /// The groups around the current one.
    outer: Vec<RtfGroup>,
    /// Characters still to be skipped after `\\u`.
    skip: usize,
    /// Characters given as bytes in `encoding`, which may take several.
    encoded: Vec<u8>,
    /// The first half of a character given as two `\\u`.
    high_surrogate: Option<u16>,
    text: TextBuffer,
    ended: bool,
    cancelled: &'a AtomicBool,
}

impl<'a, R: io::BufRead> RtfText<'a, R> {
    fn new(input: R, cancelled: &'a AtomicBool) -> Self {
        Self {
            input,
            encoding: WINDOWS_1252,
            group: RtfGroup {
                hidden: false,
                fallback: 1,
            },
            outer: Vec::new(),
            skip: 0,
            encoded: Vec::new(),
            high_surrogate: None,
            text: TextBuffer::default(),
            ended: false,
            cancelled,
        }
    }

    fn next(&mut self) -> io::Result<Option<u8>> {
        let Some(&byte) = self.input.fill_buf()?.first() else {
            return Ok(None);
        };
        self.input.consume(1);
        Ok(Some(byte))
    }

    /// The next byte, which is left to be read, if it is one that is `wanted`.
    fn next_if(&mut self, wanted: impl Fn(u8) -> bool) -> io::Result<Option<u8>> {
        let byte = self.input.fill_buf()?.first().copied();
        let byte = byte.filter(|&byte| wanted(byte));
        self.input.consume(usize::from(byte.is_some()));
        Ok(byte)
    }

    fn push(&mut self, c: char) {
        self.flush_encoded();
        if !self.group.hidden {
            self.text.push(c);
        }
    }

    fn push_encoded(&mut self, byte: u8) {
        if self.skip > 0 {
            self.skip -= 1;
        } else if !self.group.hidden {
            self.encoded.push(byte);
        }
    }

    fn flush_encoded(&mut self) {
        if !self.encoded.is_empty() {
            let (chars, _) = self.encoding.decode_without_bom_handling(&self.encoded);
            chars.chars().for_each(|c| self.text.push(c));
            self.encoded.clear();
        }
    }

    /// Reads the next character, group or command. Returns `false` at the end.
    fn step(&mut self) -> io::Result<bool> {
        let Some(byte) = self.next()? else {
            return Ok(false);
        };
        match byte {
            b'{' => {
                self.flush_encoded();
                self.skip = 0;
                self.outer.push(self.group);
                return Ok(self.outer.len() < MAX_GROUPS);
            }
            b'}' => {
                self.flush_encoded();
                self.skip = 0;
                let Some(group) = self.outer.pop() else {
                    return Ok(false);
                };
                self.group = group;
            }
            b'\\' => return self.command(),
            b'\r' | b'\n' => {}
            _ => self.push_encoded(byte),
        }
        Ok(true)
    }

    fn command(&mut self) -> io::Result<bool> {
        let mut word = String::new();
        // The longest known command has 32 letters
        while word.len() < 32
            && let Some(letter) = self.next_if(|byte| byte.is_ascii_alphabetic())?
        {
            word.push(char::from(letter));
        }
        if word.is_empty() {
            let Some(symbol) = self.next()? else {
                return Ok(false);
            };
            match symbol {
                b'\'' => {
                    let mut value = 0;
                    for _ in 0..2 {
                        let digit = self.next_if(|byte| byte.is_ascii_hexdigit())?;
                        let digit = digit.and_then(|digit| char::from(digit).to_digit(16));
                        value = value * 16 + digit.unwrap_or_default() as u8;
                    }
                    self.push_encoded(value);
                }
                b'\\' | b'{' | b'}' => self.push_encoded(symbol),
                b'~' | b'\r' | b'\n' => self.push(' '),
                b'_' => self.push('-'),
                // Marks a group that readers may not know, such as a theme
                b'*' => self.group.hidden = true,
                _ => {}
            }
            return Ok(true);
        }
        let mut number = String::new();
        if let Some(minus) = self.next_if(|byte| byte == b'-')? {
            number.push(char::from(minus));
        }
        while number.len() < 11
            && let Some(digit) = self.next_if(|byte| byte.is_ascii_digit())?
        {
            number.push(char::from(digit));
        }
        self.next_if(|byte| byte == b' ')?;
        let number = number.parse::<i64>().ok();
        match word.as_str() {
            "u" => {
                // Written as a signed 16 bit number
                self.push_utf16(number.unwrap_or_default() as u16);
                self.skip = self.group.fallback;
            }
            "uc" => {
                self.group.fallback = number
                    .and_then(|count| usize::try_from(count).ok())
                    .unwrap_or(1);
            }
            "ansicpg" => {
                let label = match number {
                    Some(932) => "shift_jis".to_string(),
                    Some(936) => "gbk".to_string(),
                    Some(949) => "euc-kr".to_string(),
                    Some(950) => "big5".to_string(),
                    number => format!("windows-{}", number.unwrap_or_default()),
                };
                self.encoding = Encoding::for_label(label.as_bytes()).unwrap_or(WINDOWS_1252);
            }
            "bin" => {
                let length = number
                    .and_then(|length| u64::try_from(length).ok())
                    .unwrap_or_default();
                io::copy(&mut self.input.by_ref().take(length), &mut io::sink())?;
            }
            "par" | "line" | "tab" | "cell" | "row" | "sect" | "page" => self.push(' '),
            "emdash" => self.push('—'),
            "endash" => self.push('–'),
            "lquote" => self.push('‘'),
            "rquote" => self.push('’'),
            "ldblquote" => self.push('“'),
            "rdblquote" => self.push('”'),
            "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "object" | "fldinst" => {
                self.group.hidden = true;
            }
            _ => {}
        }
        Ok(true)
    }

    fn push_utf16(&mut self, unit: u16) {
        let units = self.high_surrogate.take().into_iter().chain([unit]);
        for c in char::decode_utf16(units) {
            match c {
                Ok(c) => self.push(c),
                Err(_) if (0xd800..0xdc00).contains(&unit) => self.high_surrogate = Some(unit),
                Err(_) => {}
            }
        }
    }
}

impl<R: io::BufRead> Read for RtfText<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.text.text.len() < buf.len() && !self.ended {
            if self.cancelled.load(Ordering::Relaxed) {
                return Ok(0);
            }
            self.ended = !self.step()?;
        }
        if self.ended {
            self.flush_encoded();
        }
        Ok(self.text.take(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static RUNNING: AtomicBool = AtomicBool::new(false);

    fn markup(bytes: &[u8]) -> String {
        let mut text = String::new();
        MarkupText::new(bytes, &RUNNING)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    fn rtf(bytes: &[u8]) -> String {
        let mut text = String::new();
        RtfText::new(bytes, &RUNNING)
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    #[test]
    fn markup_joins_what_is_shown_as_one_word_and_separates_the_rest() {
        assert_eq!(
            markup(b"<p>quar<b class=\"a>b\">ter</b>ly\n  budget</p>x"),
            " quarterly budget x"
        );
        assert_eq!(
            markup(
                b"<w:p><w:r><w:t>quar</w:t></w:r><w:r><w:t>terly</w:t></w:r></w:p><w:p>next</w:p>"
            ),
            " quarterly next "
        );
        assert_eq!(
            markup(b"<text:p>a<text:s/>b<text:tab/>c</text:p>"),
            " a b c "
        );
        assert_eq!(markup(b"<c><v>12</v></c><c><v>34</v></c>"), " 12 34 ");
        assert_eq!(markup(b"a<s>b</s>"), "ab");
    }

    #[test]
    fn markup_leaves_out_what_is_not_shown() {
        assert_eq!(markup(b"a<script>if (x<y) '</b>'</script >b"), "ab");
        assert_eq!(markup(b"a<style>p{}</STYLE>b<!-- <p> -- > c -->d"), "abd");
        assert_eq!(
            markup(b"<?xml version='1.0'?>a<binary id='x'>QUJD</binary>b"),
            "ab"
        );
        assert_eq!(markup(b"<script src='x'/>shown"), "shown");
    }

    #[test]
    fn markup_resolves_entities_and_keeps_loose_signs() {
        assert_eq!(
            markup(b"caf&eacute; &amp; R&#38;D &#x20ac;5&nbsp;x"),
            "café & R&D €5 x"
        );
        assert_eq!(
            markup(b"a < b & c &unknown; AT&T"),
            "a < b & c &unknown; AT&T"
        );
        assert_eq!(
            markup("co\u{ad}operate &yuml;&szlig;".as_bytes()),
            "cooperate ÿß"
        );
    }

    #[test]
    fn markup_is_read_in_its_encoding() {
        let (russian, encoding, _) = encoding_rs::WINDOWS_1251.encode("Привет");
        assert_eq!(encoding, encoding_rs::WINDOWS_1251);
        let xml = [
            &b"<?xml version=\"1.0\" encoding=\"windows-1251\"?>"[..],
            &russian,
        ]
        .concat();
        assert_eq!(markup(&xml), "Привет");
        let html = [&b"<meta charset=windows-1251>"[..], &russian].concat();
        assert_eq!(markup(&html), "Привет");
        let utf16: Vec<u8> = "\u{feff}<p>é"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(markup(&utf16), " é");
        // A character across the end of what was read for the encoding
        let long = format!("{}é", "a".repeat(ENCODING_HINT - 1));
        assert_eq!(markup(long.as_bytes()), long);
    }

    #[test]
    fn rtf_gives_its_text_only() {
        assert_eq!(
            rtf(br"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\*\generator Word;}quar{\b ter}ly\par bud\-get\~x \{y\}}"),
            "quarterly budget x {y}"
        );
        assert_eq!(
            rtf(br"{\rtf1\ansicpg1251 \'cf\'f0\'e8 \u1074?\u-4051?}"),
            "При в\u{f02d}"
        );
        assert_eq!(rtf(br"{\rtf1\uc2 \u233 e'x\u55357 ??\u56832 ??y}"), "éx😀y");
        assert_eq!(rtf(br"{\rtf1\ansicpg932 \'93\'fa\'96\'7b}"), "日本");
        assert_eq!(rtf(b"{\\rtf1 a{\\pict\\bin3 }}}b}c"), "ac");
        assert_eq!(rtf(b"{\\rtf1 cut \\"), "cut ");
    }

    #[test]
    fn hostile_input_ends() {
        assert_eq!(rtf(&b"{".repeat(MAX_GROUPS * 3)), "");
        assert_eq!(markup(&b"<".repeat(100_000)).len(), 100_000);
        assert_eq!(markup(b"a<p title=\"never closed"), "a");
        let cancelled = AtomicBool::new(true);
        let mut text = MarkupText::new(io::repeat(b'<'), &cancelled).unwrap();
        assert_eq!(text.read(&mut [0; 8]).unwrap(), 0);
    }

    #[test]
    fn the_name_and_the_start_tell_the_kind() {
        let kind = |name: &str, head: &[u8]| DocumentKind::of(Path::new(name), head);
        assert!(matches!(
            kind("A.EPUB", ZIP_MAGIC),
            Some(DocumentKind::Zip(_))
        ));
        assert!(matches!(
            kind("a.fb2.zip", ZIP_MAGIC),
            Some(DocumentKind::Zip(_))
        ));
        assert!(kind("a.zip", ZIP_MAGIC).is_none());
        assert!(kind("a.docx", b"\xd0\xcf\x11\xe0").is_none());
        assert!(matches!(kind("a.htm", b"<htm"), Some(DocumentKind::Markup)));
        assert!(matches!(kind("a.rtf", b"{\\rtf"), Some(DocumentKind::Rtf)));
        assert!(kind("a.rtf", b"text").is_none());
        assert!(kind("a.txt", b"text").is_none());
    }
}
