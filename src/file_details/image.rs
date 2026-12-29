//! Images: their size, and what the camera wrote into them as Exif data.

use ::image::{ImageDecoder, ImageReader};
use exif::{Exif, In, Rational, Tag, Value};
use jiff::civil::DateTime;
use std::fs::File;
use std::io::{BufReader, Seek};
use std::path::Path;

use super::{Field, FileDetails};
use crate::large_image::is_heif;

/// Files in formats based on TIFF, like raw photos, are read whole up to this size.
const MAX_EXIF_FILE: u64 = 256 << 20;

pub(super) fn read(path: &Path, details: &mut FileDetails) {
    let exif = read_exif(path);
    let exif_number = |tag| {
        exif.as_ref()?
            .get_field(tag, In::PRIMARY)?
            .value
            .get_uint(0)
    };

    let decoder = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .ok()
        .and_then(|reader| reader.into_decoder().ok());
    let size = match &decoder {
        Some(decoder) => Some(decoder.dimensions()),
        None => exif_number(Tag::PixelXDimension).zip(exif_number(Tag::PixelYDimension)),
    };
    if let Some((width, height)) = size {
        // These orientations turn the image a quarter
        let turned = matches!(exif_number(Tag::Orientation), Some(5..=8))
            && (decoder.is_none() || !is_heif(path));
        let (width, height) = if turned {
            (height, width)
        } else {
            (width, height)
        };
        let megapixels = f64::from(width) * f64::from(height) / 1e6;
        if megapixels >= 0.1 {
            details.text(
                Field::Dimensions,
                format!("{width} × {height} ({megapixels:.1} MP)"),
            );
        } else {
            details.dimensions(width.into(), height.into());
        }
    }
    if let Some(decoder) = &decoder {
        let bits = decoder.original_color_type().bits_per_pixel();
        details.text(Field::ColorDepth, bits.to_string());
    }
    if let Some(exif) = &exif {
        read_photo(exif, details);
    }
}

fn read_exif(path: &Path) -> Option<Exif> {
    let mut file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_EXIF_FILE {
        return None;
    }
    file.rewind().ok()?;
    exif::Reader::new()
        .continue_on_error(true)
        .read_from_container(&mut BufReader::new(file))
        .or_else(|err| err.distill_partial_result(|_| {}))
        .ok()
}

fn read_photo(exif: &Exif, details: &mut FileDetails) {
    let text = |tag| ascii(exif, tag);
    let shown = |tag| {
        let field = exif.get_field(tag, In::PRIMARY)?;
        Some(field.display_value().with_unit(exif).to_string())
    };

    details.text_opt(Field::Description, text(Tag::ImageDescription));
    let taken = text(Tag::DateTimeOriginal).or_else(|| text(Tag::DateTimeDigitized));
    if let Some(time) = taken.and_then(|taken| exif_time(&taken)) {
        details.rows.push((Field::Taken, super::Value::Time(time)));
    }
    details.text_opt(
        Field::Camera,
        camera_name(text(Tag::Make), text(Tag::Model)),
    );
    details.text_opt(Field::Lens, text(Tag::LensModel));

    let sensitivity = exif
        .get_field(Tag::PhotographicSensitivity, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .map(|iso| format!("ISO {iso}"));
    let exposure: Vec<_> = [
        rational(exif, Tag::ExposureTime).and_then(|_| shown(Tag::ExposureTime)),
        rational(exif, Tag::FNumber).and_then(|_| shown(Tag::FNumber)),
        sensitivity,
    ]
    .into_iter()
    .flatten()
    .collect();
    details.text(Field::Exposure, exposure.join(", "));
    details.text_opt(
        Field::FocalLength,
        rational(exif, Tag::FocalLength).map(|length| format!("{} mm", round(length))),
    );

    let latitude = coordinate(exif, Tag::GPSLatitude, Tag::GPSLatitudeRef, "S", 90.0);
    let longitude = coordinate(exif, Tag::GPSLongitude, Tag::GPSLongitudeRef, "W", 180.0);
    if let Some((latitude, longitude)) = latitude.zip(longitude) {
        details.text(Field::Location, format!("{latitude:.5}, {longitude:.5}"));
    }
    if let Some(altitude) = rational(exif, Tag::GPSAltitude) {
        let below_sea = exif
            .get_field(Tag::GPSAltitudeRef, In::PRIMARY)
            .and_then(|field| field.value.get_uint(0))
            == Some(1);
        let altitude = if below_sea { -altitude } else { altitude };
        details.text(Field::Altitude, format!("{altitude:.0} m"));
    }
    details.text_opt(Field::Author, text(Tag::Artist));
    details.text_opt(Field::Copyright, text(Tag::Copyright));
    details.text_opt(Field::Software, text(Tag::Software));
}

/// `value` with at most one decimal.
fn round(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn ascii(exif: &Exif, tag: Tag) -> Option<String> {
    let Value::Ascii(parts) = &exif.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    let text = parts
        .iter()
        .map(|part| String::from_utf8_lossy(part).trim().to_string())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    (!text.is_empty()).then_some(text)
}

/// A number that a camera which does not know it writes as 0 or as a division by 0.
fn rational(exif: &Exif, tag: Tag) -> Option<f64> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Rational(values) => values.first().and_then(finite).filter(|value| *value > 0.0),
        _ => None,
    }
}

fn finite(value: &Rational) -> Option<f64> {
    Some(value.to_f64()).filter(|value| value.is_finite())
}

/// Degrees, minutes and seconds as degrees, below zero if `reference` holds `negative`.
fn coordinate(exif: &Exif, tag: Tag, reference: Tag, negative: &str, limit: f64) -> Option<f64> {
    let Value::Rational(parts) = &exif.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    let mut degrees = finite(parts.first()?)?;
    for (part, share) in parts[1..].iter().zip([60.0, 3600.0]) {
        degrees += finite(part).unwrap_or_default() / share;
    }
    if degrees > limit {
        return None;
    }
    let is_negative = ascii(exif, reference)?.eq_ignore_ascii_case(negative);
    Some(if is_negative { -degrees } else { degrees })
}

/// The time a camera wrote, which is in its own time zone.
fn exif_time(text: &str) -> Option<DateTime> {
    let time = exif::DateTime::from_ascii(text.as_bytes()).ok()?;
    DateTime::new(
        time.year.try_into().ok()?,
        time.month.try_into().ok()?,
        time.day.try_into().ok()?,
        time.hour.try_into().ok()?,
        time.minute.try_into().ok()?,
        time.second.try_into().ok()?,
        0,
    )
    .ok()
}

/// The model, after the maker unless the model names it already.
pub(super) fn camera_name(maker: Option<String>, model: Option<String>) -> Option<String> {
    match (maker, model) {
        (Some(maker), Some(model)) => {
            let brand = maker.split_whitespace().next().unwrap_or_default();
            if model.to_lowercase().starts_with(&brand.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{maker} {model}"))
            }
        }
        (maker, model) => model.or(maker),
    }
}
