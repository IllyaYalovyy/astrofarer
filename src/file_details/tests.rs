use std::io::{Cursor, Write};
use std::path::PathBuf;

use exif::experimental::Writer;
use exif::{Field as ExifField, In, Rational, Tag, Value as ExifValue};
use tempfile::TempDir;

use super::*;
use crate::scan::text_pdf;

/// Writes `data` to a file called `name` and returns the lines shown for it.
fn lines(name: &str, mime: &str, data: &[u8]) -> Vec<String> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, data).unwrap();
    read_lines(&path, mime)
}

fn read_lines(path: &Path, mime: &str) -> Vec<String> {
    let mime = mime.parse().unwrap();
    shown(&FileDetails::read(path, &mime))
}

/// The lines without the marks that Fluent puts around values.
fn shown(details: &FileDetails) -> Vec<String> {
    details
        .lines(true)
        .into_iter()
        .map(|line| line.replace(['\u{2068}', '\u{2069}'], ""))
        .collect()
}

fn zip_file(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in parts {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(text.as_bytes()).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

/// A JPEG of 40 by 20 pixels with these Exif fields.
fn photo(fields: &[(Tag, ExifValue)]) -> Vec<u8> {
    let fields: Vec<_> = fields
        .iter()
        .map(|(tag, value)| ExifField {
            tag: *tag,
            ifd_num: In::PRIMARY,
            value: value.clone(),
        })
        .collect();
    let mut writer = Writer::new();
    fields.iter().for_each(|field| writer.push_field(field));
    let mut exif = Cursor::new(b"Exif\0\0".to_vec());
    exif.set_position(6);
    let mut tiff = Cursor::new(Vec::new());
    writer.write(&mut tiff, false).unwrap();
    exif.write_all(tiff.get_ref()).unwrap();
    let exif = exif.into_inner();

    let mut jpeg = Cursor::new(Vec::new());
    ::image::RgbImage::new(40, 20)
        .write_to(&mut jpeg, ::image::ImageFormat::Jpeg)
        .unwrap();
    let jpeg = jpeg.into_inner();
    let mut data = jpeg[..2].to_vec();
    data.extend([0xff, 0xe1]);
    data.extend(u16::try_from(exif.len() + 2).unwrap().to_be_bytes());
    data.extend(exif);
    data.extend(&jpeg[2..]);
    data
}

fn ascii(text: &str) -> ExifValue {
    ExifValue::Ascii(vec![text.as_bytes().to_vec()])
}

fn rationals(values: &[(u32, u32)]) -> ExifValue {
    ExifValue::Rational(
        values
            .iter()
            .map(|&(num, denom)| Rational { num, denom })
            .collect(),
    )
}

#[test]
fn photo_shows_what_the_camera_wrote() {
    let data = photo(&[
        (Tag::Make, ascii("Canon")),
        (Tag::Model, ascii("Canon EOS R6")),
        (Tag::Orientation, ExifValue::Short(vec![6])),
        (Tag::DateTimeOriginal, ascii("2024:05:06 07:08:09")),
        (Tag::LensModel, ascii("RF35mm F1.8")),
        (Tag::ExposureTime, rationals(&[(1, 250)])),
        (Tag::FNumber, rationals(&[(28, 10)])),
        (Tag::PhotographicSensitivity, ExifValue::Short(vec![100])),
        (Tag::FocalLength, rationals(&[(35, 1)])),
        (Tag::GPSLatitudeRef, ascii("S")),
        (Tag::GPSLatitude, rationals(&[(33, 1), (30, 1), (0, 1)])),
        (Tag::GPSLongitudeRef, ascii("E")),
        (Tag::GPSLongitude, rationals(&[(151, 1), (15, 1), (0, 1)])),
    ]);
    assert_eq!(
        lines("photo.jpg", "image/jpeg", &data),
        [
            // Turned a quarter by its orientation
            "Dimensions: 20 × 40".to_string(),
            "Color depth: 24 bits per pixel".to_string(),
            format!(
                "Taken: {}",
                format_civil("2024-05-06T07:08:09".parse().unwrap(), true)
            ),
            "Camera: Canon EOS R6".to_string(),
            "Lens: RF35mm F1.8".to_string(),
            "Exposure: 1/250 s, f/2.8, ISO 100".to_string(),
            "Focal length: 35 mm".to_string(),
            "Location: -33.50000, 151.25000".to_string(),
        ]
    );
}

#[test]
fn heic_photo_is_measured_upright() {
    heifer::image_crate::register_image_decoder_hooks();
    // Its Exif orientation repeats the turn that its container already tells
    let photo = include_bytes!("../../samples/photo/portrait.heic");
    assert_eq!(
        lines("photo.heic", "image/heif", photo),
        ["Dimensions: 120 × 160", "Color depth: 24 bits per pixel"]
    );
}

#[test]
fn avif_photo_is_measured_upright() {
    heifer::image_crate::register_image_decoder_hooks();
    // Its Exif orientation repeats the turn that its container already tells
    let photo = include_bytes!("../../samples/photo/portrait.avif");
    assert_eq!(
        lines("photo.avif", "image/avif", photo),
        ["Dimensions: 120 × 160", "Color depth: 24 bits per pixel"]
    );
}

#[test]
fn values_a_camera_did_not_know_are_left_out() {
    let data = photo(&[
        (Tag::Model, ascii("  ")),
        (Tag::DateTimeOriginal, ascii("0000:00:00 00:00:00")),
        (Tag::ExposureTime, rationals(&[(0, 0)])),
        (Tag::FNumber, rationals(&[(0, 1)])),
        (Tag::GPSLatitudeRef, ascii("N")),
        (Tag::GPSLatitude, rationals(&[(0, 0), (0, 0), (0, 0)])),
        (Tag::GPSLongitudeRef, ascii("E")),
        (Tag::GPSLongitude, rationals(&[(0, 0), (0, 0), (0, 0)])),
    ]);
    assert_eq!(
        lines("photo.jpg", "image/jpeg", &data),
        ["Dimensions: 40 × 20", "Color depth: 24 bits per pixel"]
    );
}

/// One second of silence, with a title and an artist.
fn wav() -> Vec<u8> {
    let mut info = b"INFO".to_vec();
    for (name, text) in [(b"INAM", b"Song\0\0"), (b"IART", b"Band\0\0")] {
        info.extend(name);
        info.extend(6u32.to_le_bytes());
        info.extend(text);
    }
    let mut data = b"WAVEfmt ".to_vec();
    data.extend(16u32.to_le_bytes());
    data.extend([1, 0, 2, 0]);
    data.extend(8000u32.to_le_bytes());
    data.extend(32000u32.to_le_bytes());
    data.extend([4, 0, 16, 0]);
    data.extend(b"LIST");
    data.extend(u32::try_from(info.len()).unwrap().to_le_bytes());
    data.extend(info);
    data.extend(b"data");
    data.extend(32000u32.to_le_bytes());
    data.extend([0; 32000]);
    let mut file = b"RIFF".to_vec();
    file.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    file.extend(data);
    file
}

#[test]
fn audio_shows_tags_and_format() {
    assert_eq!(
        lines("song.wav", "audio/x-wav", &wav()),
        [
            "Title: Song",
            "Artist: Band",
            "Duration: 0:01",
            "Audio: WAV, 8 kHz, 16 bit, stereo",
            "Bit rate: 256 kbit/s",
        ]
    );
}

#[test]
fn video_shows_its_streams() {
    let answer = r#"{
        "streams": [
            {"codec_type": "video", "codec_name": "mjpeg", "width": 600, "height": 600,
             "disposition": {"attached_pic": 1}},
            {"codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
             "avg_frame_rate": "30000/1001", "color_transfer": "arib-std-b67",
             "side_data_list": [{"side_data_type": "Display Matrix", "rotation": -90}]},
            {"codec_type": "audio", "codec_name": "aac", "sample_rate": "44100", "channels": 6,
             "tags": {"language": "eng"}},
            {"codec_type": "audio", "codec_name": "opus", "sample_rate": "48000", "channels": 1,
             "tags": {"language": "und"}},
            {"codec_type": "subtitle", "tags": {"LANGUAGE": "fra"}},
            {"codec_type": "data"}
        ],
        "format": {
            "format_long_name": "QuickTime / MOV", "duration": "3725.4", "bit_rate": "52000000",
            "tags": {"title": "Trip", "creation_time": "1904-01-01T00:00:00.000000Z",
                     "com.apple.quicktime.make": "Apple",
                     "com.apple.quicktime.model": "iPhone 15",
                     "location": "+37.7749-122.4194+010.000/"}
        }
    }"#;
    let mut details = FileDetails::default();
    media::read_probed(answer.as_bytes(), &mut details);
    assert_eq!(
        shown(&details),
        [
            "Title: Trip",
            "Duration: 1:02:05",
            "Dimensions: 2160 × 3840",
            "Video: H.265, HDR (HLG)",
            "Frame rate: 29.97 fps",
            "Audio: AAC, 44.1 kHz, 6 channels, eng",
            "Audio: Opus, 48 kHz, mono",
            "Subtitles: fra",
            "Bit rate: 52.0 Mbit/s",
            "Container: QuickTime / MOV",
            "Camera: Apple iPhone 15",
            "Location: 37.77490, -122.41940",
        ]
    );
}

#[test]
fn unusable_answers_add_nothing() {
    for answer in ["", "{}", "[]", r#"{"streams": 3}"#] {
        let mut details = FileDetails::default();
        media::read_probed(answer.as_bytes(), &mut details);
        assert_eq!(details, FileDetails::default(), "{answer}");
    }
}

#[test]
fn pdf_shows_its_information() {
    let mut details = FileDetails::default();
    document::read_pdf_info(
        "Title:           Report: part 1\nAuthor:\nCreationDate:    2024-05-06\n\
         Pages:           10\nPage size:       595.276 x 841.89 pts (A4)\nPDF version:     1.7\n",
        &mut details,
    );
    assert_eq!(
        shown(&details),
        [
            "Title: Report: part 1",
            "Pages: 10",
            "Page size: 210 × 297 mm (A4)",
            "Content created: 2024-05-06",
            "PDF version: 1.7",
        ]
    );

    find_pdfinfo();
    let lines = lines("-minutes.pdf", "application/pdf", &text_pdf(&["Agenda"]));
    assert!(lines.contains(&"Pages: 1".to_string()), "{lines:?}");
}

fn find_pdfinfo() -> PathBuf {
    crate::scan::find_program("pdfinfo").expect("pdfinfo (poppler-utils) is needed to test PDFs")
}

#[test]
fn office_document_shows_its_properties() {
    let data = zip_file(&[
        (
            "docProps/core.xml",
            r#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="c" xmlns:dc="d" xmlns:dcterms="t">
            <dc:title>Q&amp;A &#8212; draft</dc:title><dc:creator>Ann</dc:creator>
            <cp:lastModifiedBy>Bo</cp:lastModifiedBy>
            <dcterms:created>2024-05-06</dcterms:created></cp:coreProperties>"#,
        ),
        (
            "docProps/app.xml",
            "<Properties><Pages>3</Pages><Words>512</Words>\
             <Application>Microsoft Office Word</Application></Properties>",
        ),
    ]);
    let mime = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
    assert_eq!(
        lines("letter.docx", mime, &data),
        [
            "Title: Q&A — draft",
            "Author: Ann",
            "Pages: 3",
            "Words: 512",
            "Content created: 2024-05-06",
            "Edited by: Bo",
            "Application: Microsoft Office Word",
        ]
    );
}

#[test]
fn open_document_and_epub_show_their_properties() {
    let meta = r#"<office:document-meta xmlns:office="o" xmlns:meta="m" xmlns:dc="d"><office:meta>
        <dc:title>Budget</dc:title><meta:initial-creator>Ann</meta:initial-creator>
        <dc:creator>Bo</dc:creator><meta:keyword>money</meta:keyword><meta:keyword>2024</meta:keyword>
        <meta:document-statistic meta:table-count="2" meta:cell-count="40"/>
        </office:meta></office:document-meta>"#;
    assert_eq!(
        lines(
            "budget.ods",
            "application/vnd.oasis.opendocument.spreadsheet",
            &zip_file(&[("meta.xml", meta)]),
        ),
        [
            "Title: Budget",
            "Author: Ann",
            "Keywords: money, 2024",
            "Sheets: 2",
            "Edited by: Bo",
        ]
    );

    let container =
        r#"<container><rootfiles><rootfile full-path="OPS/book.opf"/></rootfiles></container>"#;
    let package = r#"<package><metadata xmlns:dc="d"><dc:title>Novel</dc:title>
        <dc:creator>Ann</dc:creator><dc:creator>Bo</dc:creator><dc:date>2012</dc:date>
        <dc:language>en</dc:language></metadata></package>"#;
    let book = zip_file(&[
        ("META-INF/container.xml", container),
        ("OPS/book.opf", package),
    ]);
    assert_eq!(
        lines("novel.epub", "application/epub+zip", &book),
        [
            "Title: Novel",
            "Author: Ann, Bo",
            "Published: 2012",
            "Language: en",
        ]
    );
}

#[test]
fn broken_and_special_files_are_harmless() {
    for (name, mime) in [
        ("a.jpg", "image/jpeg"),
        ("a.docx", "application/vnd.openxmlformats-officedocument.x"),
        ("a.odt", "application/vnd.oasis.opendocument.text"),
        ("a.epub", "application/epub+zip"),
        ("a.txt", "text/plain"),
    ] {
        assert!(lines(name, mime, b"not what the name says").is_empty());
    }

    // Opening a pipe that nobody writes to would never return
    let dir = TempDir::new().unwrap();
    let pipe = dir.path().join("pipe.jpg");
    let status = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(status.success());
    assert!(read_lines(&pipe, "image/jpeg").is_empty());
}

#[test]
fn long_values_are_cut_and_tidied() {
    let mut details = FileDetails::default();
    details.text(Field::Title, " two\n\twords\0 ");
    details.text(Field::Description, "é".repeat(MAX_VALUE_CHARS + 1));
    assert_eq!(
        shown(&details),
        [
            "Title: two words".to_string(),
            format!("Description: {}…", "é".repeat(MAX_VALUE_CHARS)),
        ]
    );
}

#[test]
fn slow_helper_is_stopped_and_long_answer_is_cut() {
    let start = Instant::now();
    let slow = run_helper(Command::new("sleep").arg("60"), Duration::from_millis(100));
    assert!(slow.is_none());
    assert!(start.elapsed() < Duration::from_secs(30));

    let (answer, _) = run_helper(Command::new("yes").arg("text"), Duration::from_secs(30)).unwrap();
    assert_eq!(answer.len() as u64, MAX_HELPER_OUTPUT);
}
