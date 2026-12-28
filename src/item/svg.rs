//! SVG files for previews.
//!
//! The toolkit parses an SVG on the window's thread, where it reads every file the SVG refers to
//! and unpacks without a limit. [`load`] therefore parses it first, with the same parser.

use flate2::read::GzDecoder;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Display;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use usvg::fontdb::Database;
use usvg::{ImageHrefResolver, Options, Tree, WriteOptions};

use crate::large_image::{MB_TO_BYTES, exceeds_memory_limit};
use crate::regular_file;

/// Larger files get no preview.
pub const MAX_FILE_BYTES: u64 = 8 * 1000 * 1000;
/// An SVG gets no preview if its text and that of all SVGs embedded in it take more than this
/// once gzip and entities are expanded, counting an embedded one each time it is used.
pub const MAX_UNPACKED_BYTES: u64 = 16 * 1000 * 1000;

/// How deep the parser follows entities that refer to entities.
const ENTITY_DEPTH: usize = 10;

const TOO_LARGE: &str = "it, or a picture embedded in it, is too large once unpacked";

/// The fonts that the toolkit draws with.
static FONTS: LazyLock<Arc<Database>> = LazyLock::new(|| {
    let mut fonts = Database::new();
    fonts.load_system_fonts();
    Arc::new(fonts)
});

/// Reads the SVG at `path` for the toolkit, without its references to other files. The error
/// says why it cannot be shown. `max_image_mb` is the memory that a picture embedded in it may
/// take once decoded, and that the data of all of them may take.
pub fn load(path: &Path, max_image_mb: u64) -> Result<Vec<u8>, String> {
    let data = regular_file::read(path, MAX_FILE_BYTES).map_err(|err| err.to_string())?;
    contain(data, max_image_mb)
}

fn contain(data: Vec<u8>, max_image_mb: u64) -> Result<Vec<u8>, String> {
    let mut text_left = MAX_UNPACKED_BYTES;
    let text = unpack(&data, &mut text_left).map_err(|unfit| match unfit {
        Unfit::TooLarge => TOO_LARGE.to_string(),
        Unfit::Unreadable(err) => err,
    })?;
    let embedded = Mutex::new(Embedded {
        text_left,
        data_left: max_image_mb * MB_TO_BYTES,
        max_image_mb,
        too_large: false,
        left_out: false,
    });

    let resolve_known = ImageHrefResolver::default_data_resolver();
    let options = Options {
        fontdb: FONTS.clone(),
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(|mime, data, options| {
                let fits = embedded.lock().unwrap().admit(mime, &data);
                fits.then(|| resolve_known(mime, data, options)).flatten()
            }),
            resolve_string: Box::new(|_, _| {
                embedded.lock().unwrap().left_out = true;
                None
            }),
        },
        ..Options::default()
    };
    let tree = Tree::from_str(&text, &options).map_err(|err| err.to_string())?;
    let embedded = embedded.lock().unwrap();
    if embedded.too_large {
        return Err(TOO_LARGE.to_string());
    }
    if !embedded.left_out {
        return Ok(data);
    }
    let rewritten = tree.to_string(&WriteOptions::default());
    if rewritten.len() as u64 > MAX_UNPACKED_BYTES {
        return Err(TOO_LARGE.to_string());
    }
    Ok(rewritten.into_bytes())
}

/// Why something cannot be left to the toolkit.
enum Unfit {
    TooLarge,
    Unreadable(String),
}

/// What an SVG may still embed. The parser asks anew each time that a picture is used, and
/// each use counts.
struct Embedded {
    text_left: u64,
    data_left: u64,
    max_image_mb: u64,
    too_large: bool,
    /// Something the SVG refers to is not shown
    left_out: bool,
}

impl Embedded {
    /// Whether the toolkit may have this embedded picture. None may follow one that is too large.
    fn admit(&mut self, mime: &str, data: &[u8]) -> bool {
        if self.too_large {
            return false;
        }
        match self.check(mime, data) {
            Ok(()) => return true,
            Err(Unfit::TooLarge) => self.too_large = true,
            Err(Unfit::Unreadable(_)) => self.left_out = true,
        }
        false
    }

    fn check(&mut self, mime: &str, data: &[u8]) -> Result<(), Unfit> {
        spend(&mut self.data_left, data.len())?;
        if matches!(mime, "image/svg+xml" | "text/plain") && image::guess_format(data).is_err() {
            return unpack(data, &mut self.text_left).map(|_| ());
        }
        let (width, height) = image::ImageReader::new(Cursor::new(data))
            .with_guessed_format()
            .map_err(image::ImageError::from)
            .and_then(image::ImageReader::into_dimensions)
            .map_err(|err| Unfit::Unreadable(err.to_string()))?;
        if exceeds_memory_limit(width, height, self.max_image_mb) {
            return Err(Unfit::TooLarge);
        }
        Ok(())
    }
}

/// Takes `bytes` off what is `left`.
fn spend(left: &mut u64, bytes: usize) -> Result<(), Unfit> {
    let rest = left.checked_sub(bytes as u64);
    *left = rest.unwrap_or(0);
    rest.map(|_| ()).ok_or(Unfit::TooLarge)
}

/// The text of an SVG that may be compressed. Its size with its entities expanded is taken off
/// what is `left`, also if it turns out to be unreadable.
fn unpack<'a>(data: &'a [u8], left: &mut u64) -> Result<Cow<'a, str>, Unfit> {
    let unreadable = |err: &dyn Display| Unfit::Unreadable(err.to_string());
    let text = if data.starts_with(&[0x1f, 0x8b]) {
        let mut text = Vec::new();
        let read = GzDecoder::new(data).take(*left + 1).read_to_end(&mut text);
        spend(left, text.len())?;
        read.map_err(|err| unreadable(&err))?;
        Cow::Owned(String::from_utf8(text).map_err(|err| unreadable(&err))?)
    } else {
        spend(left, data.len())?;
        Cow::Borrowed(str::from_utf8(data).map_err(|err| unreadable(&err))?)
    };
    spend(left, expanded_len(&text) - text.len())?;
    Ok(text)
}

/// The size of `text` once the parser has replaced its entities, or more. The time it takes grows
/// with the size of `text` alone: the names and values it reads do not overlap, but for values in
/// single quotes with those in double quotes.
fn expanded_len(text: &str) -> usize {
    let entities: Vec<(&str, &str)> = text
        .match_indices("<!ENTITY")
        .filter_map(|(start, keyword)| entity(&text[start + keyword.len()..]))
        .collect();
    let mut sizes = HashMap::new();
    for _ in 0..=ENTITY_DEPTH {
        let mut next = HashMap::new();
        for (name, value) in &entities {
            let size = next.entry(*name).or_insert(0);
            // Of several entities with one name, any may be the one in effect
            *size = usize::max(*size, len_with(value, &sizes));
        }
        if next == sizes {
            break;
        }
        sizes = next;
    }
    len_with(text, &sizes)
}

/// What separates the parts of a declaration. The parser takes some characters that Rust counts
/// as white space for letters of a name.
const BLANKS: [char; 4] = [' ', '\t', '\n', '\r'];

/// The name and value declared by the text after `<!ENTITY`. A parameter entity, which has a `%`
/// before its name, is known to the parser by that name as well.
fn entity(declaration: &str) -> Option<(&str, &str)> {
    let declaration = declaration.trim_start_matches(BLANKS);
    let declaration = declaration
        .strip_prefix('%')
        .map_or(declaration, |rest| rest.trim_start_matches(BLANKS));
    // The parser wants a blank after a name. No name contains `<`, which the next declaration
    // starts with.
    let (name, rest) =
        declaration.split_once(|char: char| char == '<' || BLANKS.contains(&char))?;
    let rest = rest.trim_start_matches(BLANKS);
    let quote = rest
        .chars()
        .next()
        .filter(|char| matches!(char, '"' | '\''))?;
    let (value, _) = rest[1..].split_once(quote)?;
    Some((name, value))
}

/// The length of `text` plus the `sizes` of the entities it refers to.
fn len_with(text: &str, sizes: &HashMap<&str, usize>) -> usize {
    let references = text.split('&').skip(1);
    references
        .filter_map(|rest| sizes.get(rest.split_once(';')?.0))
        .fold(text.len(), |len, size| len.saturating_add(*size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use percent_encoding::{NON_ALPHANUMERIC, percent_encode};
    use std::io::Write;
    use std::time::{Duration, Instant};

    const MAX_IMAGE_MB: u64 = 500;

    fn svg(content: &str) -> Vec<u8> {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
             width='100' height='100'>{content}</svg>"
        )
        .into_bytes()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    /// An SVG with `href` as a picture in it.
    fn with_image(href: &str) -> Vec<u8> {
        svg(&format!(
            "<rect id='box' width='9' height='9'/><image width='9' height='9' xlink:href='{href}'/>"
        ))
    }

    fn data_url(mime: &str, data: &[u8]) -> String {
        format!("data:{mime},{}", percent_encode(data, NON_ALPHANUMERIC))
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, width, height);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::One);
        let row = width.div_ceil(8) as usize;
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&vec![0; row * height as usize])
            .unwrap();
        drop(writer);
        data
    }

    #[test]
    fn an_ordinary_svg_reaches_the_toolkit_as_it_is() {
        let drawing = svg("<path d='M0 0L9 9' stroke='red'/><text y='20'>Text</text>");
        // As Illustrator writes them
        let entities = [
            b"<!DOCTYPE svg [<!ENTITY ns_svg 'http://www.w3.org/2000/svg'>]>".as_slice(),
            &svg("<g xmlns='&ns_svg;'><path d='M0 0L9 9'/></g>"),
        ]
        .concat();
        let small = data_url("image/svg+xml", &gzip(&drawing));
        for data in [
            gzip(&drawing),
            drawing,
            entities,
            with_image(&data_url("image/png", &png(20, 20))),
            with_image(&small),
        ] {
            assert_eq!(contain(data.clone(), MAX_IMAGE_MB), Ok(data));
        }
    }

    #[test]
    fn a_reference_to_another_file_is_left_out_and_the_rest_stays() {
        let dir = tempfile::tempdir().unwrap();
        let picture = dir.path().join("picture.png");
        std::fs::write(&picture, png(20, 20)).unwrap();
        let picture = picture.to_str().unwrap();
        let filter = format!("<filter id='f'><feImage xlink:href='{picture}'/></filter>");
        for data in [
            with_image(picture),
            gzip(&with_image(picture)),
            [
                format!("<!DOCTYPE svg [<!ENTITY p '{picture}'>]>").into_bytes(),
                with_image("&p;"),
            ]
            .concat(),
            svg(&format!(
                "{filter}<rect id='box' width='9' height='9' filter='url(#f)'/>"
            )),
        ] {
            let shown = String::from_utf8(contain(data, MAX_IMAGE_MB).unwrap()).unwrap();
            assert!(!shown.contains("picture.png"), "{shown}");
            assert!(!shown.contains("<image"), "{shown}");
            assert!(shown.contains("id=\"box\""), "{shown}");
        }
    }

    #[test]
    fn an_svg_that_unpacks_to_too_much_is_refused() {
        let spaces = " ".repeat(MAX_UNPACKED_BYTES as usize);
        let bomb = gzip(&svg(&spaces));
        let half = &svg(&spaces[spaces.len() / 2..]);
        let half = with_image(&data_url("image/svg+xml", &gzip(half)));
        assert_eq!(contain(half.clone(), MAX_IMAGE_MB), Ok(half.clone()));
        let twice = "<use xlink:href='#half'/><use xlink:href='#half'/>";
        let twice = String::from_utf8(half)
            .unwrap()
            .replace("<image", "<image id='half'")
            .replace("</svg>", &format!("{twice}</svg>"));

        let entity = |value: &str, content: &str| {
            let declaration = format!("<!DOCTYPE svg [<!-- <!ENTITY z \" --> {value}]>");
            [declaration.into_bytes(), svg(content)].concat()
        };
        let long = "x".repeat(100_000);
        let many = |reference: &str| format!("<g id='{}'/>", reference.repeat(200));
        for (name, data) in [
            ("gzip", bomb.clone()),
            ("gzip in gzip", gzip(&bomb)),
            ("embedded", with_image(&data_url("image/svg+xml", &bomb))),
            (
                "embedded as text",
                with_image(&data_url("text/plain", &bomb)),
            ),
            ("embedded once, drawn often", twice.into_bytes()),
            (
                "entity",
                entity(&format!("<!ENTITY a \"{long}\">"), &many("&a;")),
            ),
            (
                "parameter entity",
                entity(&format!("<!ENTITY % a \"{long}\">"), &many("&a;")),
            ),
            (
                "entity of entities",
                entity(
                    &format!(
                        "<!ENTITY b \"{}\"><!ENTITY a \"{long}\">",
                        "&a;".repeat(200)
                    ),
                    "<g id='&b;'/>",
                ),
            ),
        ] {
            assert!(data.len() < 1_000_000, "{name}: {}", data.len());
            assert!(contain(data, MAX_IMAGE_MB).is_err(), "{name}");
        }
    }

    /// An SVG that uses the picture `href` 1,000 times.
    fn often(href: &str) -> Vec<u8> {
        let uses = |id: &str, count| format!("<use xlink:href='#{id}'/>").repeat(count);
        svg(&format!(
            "<rect id='box' width='9' height='9'/><defs>\
             <image id='a' width='9' height='9' xlink:href='{href}'/>\
             <g id='b'>{}</g></defs>{}",
            uses("a", 50),
            uses("b", 20)
        ))
    }

    /// Whatever takes longer has done the same work again and again: an hour's worth or more.
    fn assert_soon(start: Instant, name: &str) {
        assert!(start.elapsed() < Duration::from_secs(120), "{name}");
    }

    #[test]
    fn an_embedded_svg_is_not_unpacked_beyond_the_limit_however_often_it_is_used() {
        let spaces = " ".repeat(MAX_UNPACKED_BYTES as usize);
        let large = gzip(&svg(&spaces));
        let mut cut_short = gzip(&svg(&spaces[..spaces.len() / 2]));
        cut_short.truncate(cut_short.len() - 8);
        for (name, data, unpacked) in [("too large", large, 1), ("cut short", cut_short, 2)] {
            let mut embedded = Embedded {
                text_left: MAX_UNPACKED_BYTES,
                data_left: u64::MAX,
                max_image_mb: MAX_IMAGE_MB,
                too_large: false,
                left_out: false,
            };
            for _ in 0..unpacked {
                assert!(!embedded.too_large, "{name}");
                assert!(!embedded.admit("image/svg+xml", &data), "{name}");
            }
            assert!(embedded.too_large, "{name}");
            // Would take more than an hour if it were still unpacked
            let start = Instant::now();
            for _ in 0..500_000 {
                assert!(!embedded.admit("image/svg+xml", &data), "{name}");
            }
            assert_soon(start, name);

            let data = often(&data_url("image/svg+xml", &data));
            assert!(contain(data, MAX_IMAGE_MB).is_err(), "{name}");
        }
    }

    #[test]
    fn the_data_of_an_embedded_picture_counts_each_time_it_is_used() {
        let picture = png(400, 400);
        assert!(picture.len() < 20_000);
        let href = data_url("image/png", &[picture, vec![0; 20_000]].concat());
        let data = often(&href);
        assert!(contain(data.clone(), 10).is_err());
        assert_eq!(contain(data.clone(), MAX_IMAGE_MB), Ok(data));
    }

    #[test]
    fn an_unreadable_embedded_svg_is_left_out_and_the_rest_stays() {
        let drawing = svg("<path d='M0 0L9 9'/>");
        let mut cut_short = gzip(&drawing);
        cut_short.truncate(cut_short.len() - 12);
        let latin_1 = [
            b"<?xml version='1.0' encoding='latin1'?><!--\xe9-->",
            &drawing[..],
        ];
        for data in [cut_short, latin_1.concat()] {
            let data = with_image(&data_url("image/svg+xml", &data));
            let shown = String::from_utf8(contain(data, MAX_IMAGE_MB).unwrap()).unwrap();
            assert!(!shown.contains("<image"), "{shown}");
            assert!(shown.contains("id=\"box\""), "{shown}");
        }
    }

    /// The size of all text and attribute values in `document` as the parser hands them on, or
    /// nothing if it refuses the document.
    fn parsed_len(document: &str) -> Option<usize> {
        let options = usvg::roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        };
        let document = usvg::roxmltree::Document::parse_with_options(document, options).ok()?;
        let sizes = document.descendants().map(|node| {
            let text = node.text().filter(|_| node.is_text()).map_or(0, str::len);
            let values = node.attributes().map(|attribute| attribute.value().len());
            text + values.sum::<usize>()
        });
        Some(sizes.sum())
    }

    #[test]
    fn the_parser_never_expands_a_text_to_more_than_the_entity_check_says() {
        /// Whether the parser takes the document that declares `declarations` and uses
        /// `reference` often.
        fn check(declarations: &str, reference: &str) -> bool {
            let uses = reference.repeat(100);
            let mut accepted = false;
            for content in [
                format!("<svg>{uses}</svg>"),
                format!("<svg id='{uses}'/>"),
                format!("<svg id=\"{uses}\">{uses}</svg>"),
            ] {
                let document = format!("<!DOCTYPE svg [{declarations}]>{content}");
                if let Some(len) = parsed_len(&document) {
                    accepted = true;
                    assert!(expanded_len(&document) >= len, "{document}");
                }
            }
            accepted
        }

        let long = "x".repeat(1000);
        let blanks_of_rust = ('\0'..=char::MAX).filter(|char| char.is_whitespace());
        let mut accepted = Vec::new();
        for char in blanks_of_rust.chain(['%', '<', ':', '\u{b7}', '\u{e9}', '\u{200c}']) {
            for before in [" ", "", " % ", " %", "% ", "%", " %% ", "\t%\r\n"] {
                for name in [
                    "a".to_string(),
                    format!("{char}a"),
                    format!("{char} a"),
                    format!("a{char}"),
                    format!("a{char}a"),
                    format!("a {char}"),
                    char.to_string(),
                ] {
                    for blank in [" ", "", "\n\t"] {
                        for value in [format!("\"{long}\""), format!("'{long}'")] {
                            let declaration = format!("<!ENTITY{before}{name}{blank}{value}>");
                            let plain = name.trim_matches(BLANKS);
                            for reference in [plain, "a"] {
                                if check(&declaration, &format!("&{reference};")) {
                                    accepted.push(format!("{before}{reference}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        // The parser does take these, so they were compared
        for declared in [" a", " % a", " \u{1680}a", " % \u{1680}a", " a\u{1680}"] {
            assert!(accepted.iter().any(|name| name == declared), "{declared:?}");
        }

        for (first, second) in [(long.as_str(), "x"), ("x", long.as_str())] {
            for mark in ["", "% "] {
                let twice = format!("<!ENTITY a '{first}'><!ENTITY {mark}a \"{second}\">");
                assert!(check(&twice, "&a;"));
            }
        }
        for value in ["it's <!ENTITY a 'x'>", "&#60;&lt;", "<g id='&b;'>&b;</g>"] {
            let declarations = format!("<!ENTITY b '{long}'><!ENTITY a \"{value}\">");
            check(&declarations, "&a;");
        }

        let nested = |depth: usize| {
            let inner = (1..depth)
                .map(|level| format!("<!ENTITY e{} '&e{level};&e{level};'>", level + 1))
                .rev()
                .collect::<String>();
            let declarations = format!("{inner}<!ENTITY e1 '{long}'>");
            // One use of all of them may refer to no more than 255 others
            check(&declarations, &format!("&e{depth};"))
        };
        assert!((1..=7).all(nested));
        let chain = |depth: usize| {
            let inner = (1..depth)
                .map(|level| format!("<!ENTITY e{} '&e{level};'>", level + 1))
                .collect::<String>();
            check(
                &format!("{inner}<!ENTITY e1 '{long}'>"),
                &format!("&e{depth};"),
            )
        };
        assert!((1..=ENTITY_DEPTH).all(chain));
        assert!(!chain(ENTITY_DEPTH + 1));
    }

    #[test]
    fn no_text_takes_the_entity_check_long() {
        let spaces = " ".repeat(1000);
        let percents = "%".repeat(1000);
        for repeated in [
            "<!ENTITY".to_string(),
            "<!ENTITY ".to_string(),
            "<!ENTITY a".to_string(),
            "<!ENTITY a \"".to_string(),
            "<!ENTITY a 'x <!ENTITY a \"".to_string(),
            "<!ENTITY a \"&".to_string(),
            format!("<!ENTITY{spaces}"),
            format!("<!ENTITY{percents}"),
        ] {
            let start = Instant::now();
            // The rest is a little less than what fits
            let count = (MAX_UNPACKED_BYTES as usize - 1000) / repeated.len();
            let comment = format!("<!--{}-->", repeated.repeat(count));
            let data = svg(&comment);
            let name = &repeated[..repeated.len().min(30)];
            assert_eq!(contain(data.clone(), MAX_IMAGE_MB), Ok(data), "{name}");
            assert_soon(start, name);
            // Where the parser does not expect them
            let data = [format!("<!DOCTYPE svg [{}", repeated.repeat(count)).into_bytes()];
            assert!(contain(data.concat(), MAX_IMAGE_MB).is_err(), "{name}");
            assert_soon(start, name);
        }
    }

    #[test]
    fn an_embedded_picture_may_take_no_more_memory_than_a_picture_file() {
        let data = with_image(&data_url("image/png", &png(12_000, 12_000)));
        assert!(data.len() < 1_000_000);
        assert!(contain(data.clone(), 500).is_err());
        assert_eq!(contain(data.clone(), 600), Ok(data));

        // The toolkit draws it by the type that is stated, so no other can be judged
        let disguised = data_url("image/jpeg", b"\xff\xd8\x00\xff\xc0");
        let shown = contain(with_image(&disguised), MAX_IMAGE_MB).unwrap();
        assert!(!String::from_utf8(shown).unwrap().contains("<image"));
    }
}
