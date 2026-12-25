//! Audio, read in this process where possible, and video, which `ffprobe` describes.

use lofty::config::ParseOptions;
use lofty::file::FileType;
use lofty::prelude::*;
use lofty::probe::Probe;
use serde::Deserialize;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::image::camera_name;
use super::{Field, FileDetails, HELPER_TIMEOUT, run_helper};
use crate::fl;
use crate::scan::find_program;

/// FFmpeg's program that describes audio and video files.
const FFPROBE: &str = "ffprobe";

pub(super) fn read_audio(path: &Path, details: &mut FileDetails) {
    if !read_tagged(path, details) {
        read_video(path, details);
    }
}

/// Reads an audio file in this process. Returns whether that was possible.
fn read_tagged(path: &Path, details: &mut FileDetails) -> bool {
    let file = Probe::open(path)
        .ok()
        .map(|probe| probe.options(ParseOptions::new().read_cover_art(false)))
        .and_then(|probe| probe.guess_file_type().ok());
    let Some(file) = file else {
        return false;
    };
    let file = match file.read() {
        Ok(file) => file,
        Err(err) => {
            log::debug!("failed to read tags of {}: {err}", path.display());
            return false;
        }
    };

    if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
        details.text_opt(Field::Title, tag.title());
        details.text_opt(Field::Artist, tag.artist());
        details.text_opt(Field::Album, tag.album());
        let album_artist = tag.get_string(ItemKey::AlbumArtist);
        if album_artist != tag.artist().as_deref() {
            details.text_opt(Field::AlbumArtist, album_artist);
        }
        details.text_opt(Field::Track, position(tag.track(), tag.track_total()));
        details.text_opt(Field::Disc, position(tag.disk(), tag.disk_total()));
        let published = tag
            .get_string(ItemKey::RecordingDate)
            .or_else(|| tag.get_string(ItemKey::Year));
        details.text_opt(Field::Published, published);
        details.text_opt(Field::Genre, tag.genre());
        details.text_opt(Field::Composer, tag.get_string(ItemKey::Composer));
    }

    let properties = file.properties();
    details.text_opt(Field::Duration, duration(properties.duration()));
    let audio = [
        Some(type_name(file.file_type())),
        properties.sample_rate().and_then(sample_rate),
        properties.bit_depth().map(|bits| format!("{bits} bit")),
        properties
            .channels()
            .and_then(|count| channels(count.into())),
    ];
    details.text(Field::Audio, join(audio));
    let rate = properties
        .audio_bitrate()
        .or_else(|| properties.overall_bitrate());
    details.text_opt(Field::BitRate, rate.and_then(|rate| bit_rate(rate.into())));
    true
}

fn type_name(file_type: FileType) -> String {
    match file_type {
        FileType::Aac => "AAC",
        FileType::Aiff => "AIFF",
        FileType::Ape => "Monkey's Audio",
        FileType::Flac => "FLAC",
        FileType::Mpeg => "MPEG",
        FileType::Mp4 => "MPEG-4",
        FileType::Mpc => "Musepack",
        FileType::Opus => "Opus",
        FileType::Vorbis => "Vorbis",
        FileType::Speex => "Speex",
        FileType::Wav => "WAV",
        FileType::WavPack => "WavPack",
        other => return format!("{other:?}").to_uppercase(),
    }
    .to_string()
}

/// The parts of `ffprobe`'s answer that are shown.
#[derive(Deserialize)]
struct Probed {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: Container,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Container {
    format_long_name: Option<String>,
    duration: Option<String>,
    bit_rate: Option<String>,
    tags: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Stream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u64>,
    height: Option<u64>,
    avg_frame_rate: Option<String>,
    color_transfer: Option<String>,
    sample_rate: Option<String>,
    channels: Option<u32>,
    disposition: HashMap<String, i64>,
    tags: HashMap<String, String>,
    side_data_list: Vec<SideData>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SideData {
    rotation: Option<f64>,
}

impl Stream {
    fn is(&self, codec_type: &str) -> bool {
        self.codec_type.as_deref() == Some(codec_type)
    }

    /// A cover image, which is stored as a video of one frame.
    fn is_cover(&self) -> bool {
        self.disposition.get("attached_pic") == Some(&1)
    }

    fn is_turned(&self) -> bool {
        self.side_data_list
            .iter()
            .filter_map(|data| data.rotation)
            .any(|degrees| (degrees.abs() % 180.0 - 90.0).abs() < 1.0)
    }

    fn language(&self) -> Option<String> {
        tag(&self.tags, "language").filter(|language| language != "und")
    }
}

/// Describes a video, or audio of a kind that only `ffprobe` knows.
pub(super) fn read_video(path: &Path, details: &mut FileDetails) {
    let Some(ffprobe) = find_program(FFPROBE) else {
        details.missing_program = Some(FFPROBE);
        return;
    };
    // The prefix keeps a name from being read as an address or an option
    let mut input = OsString::from("file:");
    input.push(path);
    let mut command = Command::new(ffprobe);
    command
        // A file must not make it read from the network
        .args(["-v", "quiet", "-protocol_whitelist", "file"])
        .args(["-print_format", "json", "-show_format", "-show_streams"])
        .arg(input);
    if let Some((answer, true)) = run_helper(&mut command, HELPER_TIMEOUT) {
        read_probed(&answer, details);
    }
}

/// Adds what `answer`, the JSON that `ffprobe` printed, says.
pub(super) fn read_probed(answer: &[u8], details: &mut FileDetails) {
    let Probed { streams, format } = match serde_json::from_slice(answer) {
        Ok(probed) => probed,
        Err(err) => {
            log::warn!("failed to read the answer of {FFPROBE}: {err}");
            return;
        }
    };
    details.text_opt(Field::Title, tag(&format.tags, "title"));
    details.text_opt(Field::Artist, tag(&format.tags, "artist"));
    details.text_opt(Field::Album, tag(&format.tags, "album"));
    let seconds = format.duration.and_then(|text| text.parse::<f64>().ok());
    let length = seconds.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
    details.text_opt(Field::Duration, length.and_then(duration));

    if let Some(video) = streams
        .iter()
        .find(|stream| stream.is("video") && !stream.is_cover())
    {
        if let Some((width, height)) = video.width.zip(video.height) {
            if video.is_turned() {
                details.dimensions(height, width);
            } else {
                details.dimensions(width, height);
            }
        }
        let range = match video.color_transfer.as_deref() {
            Some("smpte2084") => Some("HDR (PQ)".to_string()),
            Some("arib-std-b67") => Some("HDR (HLG)".to_string()),
            _ => None,
        };
        let codec = video.codec_name.as_deref().map(codec_name);
        details.text(Field::Video, join([codec, range]));
        details.text_opt(
            Field::FrameRate,
            video.avg_frame_rate.as_deref().and_then(frame_rate),
        );
    }
    for audio in streams.iter().filter(|stream| stream.is("audio")) {
        let rate = audio
            .sample_rate
            .as_deref()
            .and_then(|rate| rate.parse().ok());
        let parts = [
            audio.codec_name.as_deref().map(codec_name),
            rate.and_then(sample_rate),
            audio.channels.and_then(channels),
            audio.language(),
        ];
        details.text(Field::Audio, join(parts));
    }
    let subtitles: Vec<_> = streams
        .iter()
        .filter(|stream| stream.is("subtitle"))
        .map(|stream| stream.language().unwrap_or_else(|| "?".to_string()))
        .collect();
    details.text(Field::Subtitles, subtitles.join(", "));
    let bits = format.bit_rate.and_then(|rate| rate.parse::<u64>().ok());
    details.text_opt(Field::BitRate, bits.and_then(|bits| bit_rate(bits / 1000)));
    details.text_opt(Field::Container, format.format_long_name);

    let recorded = tag(&format.tags, "com.apple.quicktime.creationdate")
        .or_else(|| tag(&format.tags, "creation_time"))
        // A recorder without a clock writes the start of its calendar
        .filter(|time| !time.starts_with("1904-") && !time.starts_with("1970-"));
    if let Some(time) = recorded {
        details.time(Field::Created, &time);
    }
    let camera = camera_name(
        tag(&format.tags, "com.apple.quicktime.make"),
        tag(&format.tags, "com.apple.quicktime.model"),
    );
    details.text_opt(Field::Camera, camera);
    let location = tag(&format.tags, "location")
        .or_else(|| tag(&format.tags, "com.apple.quicktime.location.iso6709"));
    details.text_opt(Field::Location, location.as_deref().and_then(coordinates));
}

/// The value of `name`, which formats write in different cases.
fn tag(tags: &HashMap<String, String>, name: &str) -> Option<String> {
    tags.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

fn join<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

fn codec_name(name: &str) -> String {
    match name {
        "h264" => "H.264".to_string(),
        "hevc" => "H.265".to_string(),
        "mpeg2video" => "MPEG-2".to_string(),
        "mpeg4" => "MPEG-4".to_string(),
        "opus" => "Opus".to_string(),
        "vorbis" => "Vorbis".to_string(),
        "prores" => "ProRes".to_string(),
        "theora" => "Theora".to_string(),
        name if name.starts_with("pcm_") => "PCM".to_string(),
        name => name.to_uppercase(),
    }
}

/// A place such as `+37.7749-122.4194+010.0/`, in ISO 6709 format.
fn coordinates(text: &str) -> Option<String> {
    let longitude_at = text
        .char_indices()
        .skip(1)
        .find(|(_, c)| "+-".contains(*c))?
        .0;
    let (latitude, rest) = text.split_at(longitude_at);
    let end = rest
        .char_indices()
        .skip(1)
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map_or(rest.len(), |(index, _)| index);
    let latitude: f64 = latitude.parse().ok()?;
    let longitude: f64 = rest[..end].parse().ok()?;
    (latitude.abs() <= 90.0 && longitude.abs() <= 180.0)
        .then(|| format!("{latitude:.5}, {longitude:.5}"))
}

/// Frames per second from a fraction such as `30000/1001`.
fn frame_rate(text: &str) -> Option<String> {
    let (frames, seconds) = text.split_once('/')?;
    let rate = frames.parse::<f64>().ok()? / seconds.parse::<f64>().ok()?;
    (rate.is_finite() && rate > 0.0)
        .then(|| (rate * 100.0).round() / 100.0)
        .map(|rate| rate.to_string())
}

/// `3 of 9`, or the number alone if the total is unknown.
fn position(number: Option<u32>, total: Option<u32>) -> Option<String> {
    let number = number.filter(|number| *number > 0)?;
    Some(match total.filter(|total| *total > 0) {
        Some(total) => fl!("detail-position", number = number, total = total),
        None => number.to_string(),
    })
}

fn duration(duration: Duration) -> Option<String> {
    if duration.is_zero() {
        return None;
    }
    // Anything shorter still takes a second to play
    let seconds = (duration.as_secs_f64().round() as u64).max(1);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Some(if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    })
}

fn sample_rate(hertz: u32) -> Option<String> {
    (hertz > 0).then(|| format!("{} kHz", f64::from(hertz) / 1000.0))
}

fn channels(count: u32) -> Option<String> {
    (count > 0).then(|| fl!("detail-channels", count = count))
}

fn bit_rate(kilobits: u64) -> Option<String> {
    match kilobits {
        0 => None,
        1..10_000 => Some(format!("{kilobits} kbit/s")),
        _ => Some(format!("{:.1} Mbit/s", kilobits as f64 / 1000.0)),
    }
}
