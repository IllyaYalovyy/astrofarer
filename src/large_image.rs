use cosmic::widget;
use heifer::image_crate::HeifDecoder;
use image::hooks::decoding_hook_registered;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, ImageResult, Limits};
use image_extras::{xbm::XbmDecoder, xpm::XpmDecoder};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use crate::regular_file::{self, LimitedFile};

/// Bytes per pixel in RGBA format (Red, Green, Blue, Alpha = 4 bytes)
pub const RGBA_BYTES_PER_PIXEL: u64 = 4;

/// System memory reserve in MB to maintain for system stability (prevents thrashing)
/// Note: RAM checking is currently only available on Linux via procfs.
/// On Windows and macOS, only GPU buffer limits are enforced.
const SYSTEM_MEMORY_RESERVE_MB: u64 = 500;

/// Maximum memory allocation for gallery image decoding in MB.
/// Gallery mode uses the full memory budget since only one image decodes at a time.
/// This matches the ThumbCfg max_mem_mb budget for consistency.
const GALLERY_MEMORY_LIMIT_MB: u64 = 2000;

/// How much of an image is read for its dimensions.
const MAX_DIMENSIONS_READ: u64 = 64 * DECIMAL_MB_TO_BYTES;

/// A decoder that jumps to each part of an image reads one buffer for it, however small the part.
/// This lets it reach some 60,000 parts, such as the frames of an animation.
const DIMENSIONS_BUFFER_BYTES: usize = 1024;

/// How much may be read to decode an image beyond the largest size allowed for it. A decoder
/// reads again what it had buffered whenever it jumps, for some images 40 times their size.
const MAX_REREAD: u64 = 1000 * DECIMAL_MB_TO_BYTES;

/// Threshold for considering an image "large" requiring GPU tiling
/// Atlas fragment/tile size in pixels. Large images are split into fragments of this size.
/// Must match the atlas SIZE constant in libcosmic/iced/wgpu/src/image/atlas.rs
pub const ATLAS_FRAGMENT_SIZE: u32 = 4096;

/// Conversion factor: 1 MB = 1024 * 1024 bytes (binary megabyte, used for RAM calculations)
pub const MB_TO_BYTES: u64 = 1024 * 1024;

/// Conversion factor: 1 MB = 1000 * 1000 bytes (decimal megabyte, used by image crate)
/// The image crate's memory limits use decimal MB, not binary MB.
pub const DECIMAL_MB_TO_BYTES: u64 = 1000 * 1000;

/// Scale factor for HiDPI displays - decode at higher resolution than display size
/// for better quality on high-DPI screens. 1.5x provides good balance between
/// quality and memory usage and also prevets re-decoding on small windows size adjustments.
const DISPLAY_SCALE_FACTOR: f32 = 1.5;

/// Calculate optimal target dimensions for decoding based on display size.
/// Returns None if no resizing is needed (image is smaller than display).
///
/// This helps reduce memory usage by decoding large images at a resolution
/// appropriate for the display, rather than always using full resolution.
pub fn calculate_target_dimensions(
    image_width: u32,
    image_height: u32,
    display_width: u32,
    display_height: u32,
) -> Option<(u32, u32)> {
    let target_width = (display_width as f32 * DISPLAY_SCALE_FACTOR) as u32;
    let target_height = (display_height as f32 * DISPLAY_SCALE_FACTOR) as u32;

    if image_width <= target_width && image_height <= target_height {
        return None;
    }

    let image_aspect = image_width as f32 / image_height as f32;
    let target_aspect = target_width as f32 / target_height as f32;

    let (new_width, new_height) = if image_aspect > target_aspect {
        let w = target_width;
        let h = (target_width as f32 / image_aspect) as u32;
        (w, h)
    } else {
        let h = target_height;
        let w = (target_height as f32 * image_aspect) as u32;
        (w, h)
    };

    let new_width = new_width.max(1);
    let new_height = new_height.max(1);

    log::info!(
        "Calculated target dimensions: {}x{} -> {}x{} (display: {}x{}, scale: {}x)",
        image_width,
        image_height,
        new_width,
        new_height,
        display_width,
        display_height,
        DISPLAY_SCALE_FACTOR
    );

    Some((new_width, new_height))
}

/// Check if an image's dimensions would exceed the available memory budget.
/// Returns true if the image is too large to decode.
pub fn exceeds_memory_limit(width: u32, height: u32, memory_limit_mb: u64) -> bool {
    let Some(bytes_needed) = calculate_image_memory(width, height) else {
        // Overflow in calculation means it definitely exceeds any reasonable limit
        return true;
    };

    let max_bytes = memory_limit_mb * MB_TO_BYTES;
    bytes_needed > max_bytes
}

/// Check if an image should use GPU tiling for display.
/// Images larger than the atlas fragment size need to be split into tiles for GPU upload.
pub fn should_use_tiling(width: u32, height: u32) -> bool {
    width > ATLAS_FRAGMENT_SIZE || height > ATLAS_FRAGMENT_SIZE
}

/// Determine if an image should use the dedicated worker for thumbnail generation.
/// Returns (use_dedicated_worker, effective_max_mb, effective_jobs).
///
/// Large images that exceed per-worker memory budget get routed to a dedicated worker
/// with full memory budget. Smaller images use the normal parallel worker pool.
pub fn should_use_dedicated_worker(
    width: u32,
    height: u32,
    total_budget_mb: u64,
    parallel_workers: usize,
) -> (bool, u64, usize) {
    if width == 0 || height == 0 {
        log::warn!(
            "Invalid image dimensions {}x{}, using normal queue",
            width,
            height
        );
        return (false, total_budget_mb, parallel_workers);
    }

    let Some(bytes_needed) = calculate_image_memory(width, height) else {
        log::warn!(
            "Image dimensions {}x{} overflow memory calculation, using normal queue",
            width,
            height
        );
        return (false, total_budget_mb, parallel_workers);
    };

    let mb_needed = bytes_needed / MB_TO_BYTES;
    let per_worker_budget_mb = total_budget_mb / parallel_workers as u64;

    if mb_needed > per_worker_budget_mb {
        log::info!(
            "Large image {}x{} needs {}MB (exceeds per-worker {}MB), using dedicated worker",
            width,
            height,
            mb_needed,
            per_worker_budget_mb
        );
        // Use dedicated worker with full budget
        (true, total_budget_mb, 1)
    } else {
        log::debug!(
            "Normal image {}x{} needs {}MB (within per-worker {}MB), using parallel workers",
            width,
            height,
            mb_needed,
            per_worker_budget_mb
        );
        // Use parallel worker pool with shared budget
        (false, total_budget_mb, parallel_workers)
    }
}

/// Decodes the image at `path`, which may have at most `max_bytes`, within the memory `limits`.
pub fn decode_image(path: &Path, max_bytes: u64, mut limits: Limits) -> ImageResult<DynamicImage> {
    let max_read = max_bytes.saturating_add(MAX_REREAD);
    let file = regular_file::open(path, max_bytes, max_read)?;
    let mut decoder = image_decoder(path, BufReader::new(file), limits.clone())?;
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    DynamicImage::from_decoder(decoder)
}

/// The decoder for the format that the content of `file` tells, or else the ending of `path`, as
/// [`ImageReader::open`] chooses it. That one also knows the formats added to the library when
/// the app starts, but reads only from a path, and the library has no other way to ask for them.
fn image_decoder<'a>(
    path: &Path,
    file: impl BufRead + Seek + 'a,
    limits: Limits,
) -> ImageResult<Box<dyn ImageDecoder + 'a>> {
    // No content tells this format, so it stays only if the content tells none
    const UNTOLD: ImageFormat = ImageFormat::Tga;
    let mut reader = ImageReader::with_format(file, UNTOLD).with_guessed_format()?;
    if reader.format() == Some(UNTOLD) {
        let ending = path.extension().unwrap_or_default().to_ascii_lowercase();
        let added = ending
            .to_str()
            .filter(|ending| decoding_hook_registered(ending.as_ref()));
        let mut decoder: Box<dyn ImageDecoder + 'a> = match added {
            Some("xbm" | "bm") => Box::new(XbmDecoder::new(reader.into_inner())?),
            Some("xpm") => Box::new(XpmDecoder::new(reader.into_inner())?),
            Some("heic" | "heif" | "hif" | "heics" | "heifs" | "avif" | "avis") => {
                Box::new(HeifDecoder::new(reader.into_inner())?)
            }
            _ => {
                reader.clear_format();
                if let Some(format) = ImageFormat::from_extension(&ending) {
                    reader.set_format(format);
                }
                reader.limits(limits);
                return Ok(Box::new(reader.into_decoder()?));
            }
        };
        decoder.set_limits(limits)?;
        return Ok(decoder);
    }
    reader.limits(limits);
    Ok(Box::new(reader.into_decoder()?))
}

/// Whether the file at `path` is a HEIF or AVIF image, which share a container, by its content.
/// Their decoder turns it upright as the container says. The Exif orientation only repeats that
/// turn, and must not be applied as well.
pub fn is_heif(path: &Path) -> bool {
    let mut start = [0; 8];
    regular_file::open(path, u64::MAX, start.len() as u64)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start.ends_with(b"ftyp"))
}

fn open_for_dimensions(path: &Path) -> io::Result<LimitedFile> {
    regular_file::open(path, u64::MAX, MAX_DIMENSIONS_READ)
}

fn read_dimensions(path: &Path, file: &mut LimitedFile) -> ImageResult<(u32, u32)> {
    let file = BufReader::with_capacity(DIMENSIONS_BUFFER_BYTES, file);
    Ok(image_decoder(path, file, Limits::default())?.dimensions())
}

/// Get the dimensions of an image without fully decoding it
pub fn get_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    match open_for_dimensions(path) {
        Ok(mut file) => match read_dimensions(path, &mut file) {
            Ok((width, height)) => {
                log::debug!(
                    "Image dimensions: {}x{} for {}",
                    width,
                    height,
                    path.display()
                );
                Some((width, height))
            }
            Err(e) => {
                log::debug!("Failed to get dimensions for {}: {}", path.display(), e);
                None
            }
        },
        Err(e) => {
            log::debug!("Failed to open image reader for {}: {}", path.display(), e);
            None
        }
    }
}

/// Calculate the memory required to decode an image in bytes.
/// Returns None if the calculation overflows.
fn calculate_image_memory(width: u32, height: u32) -> Option<u64> {
    let pixels = (width as u64).checked_mul(height as u64)?;
    pixels.checked_mul(RGBA_BYTES_PER_PIXEL)
}

/// Check if there's sufficient system RAM to decode an image (Linux only).
/// Returns: (has_memory, error_message)
#[cfg(target_os = "linux")]
fn check_ram_available(width: u32, height: u32) -> (bool, Option<String>) {
    use procfs::Current;

    let Some(bytes_needed) = calculate_image_memory(width, height) else {
        let error_msg = format!(
            "Image dimensions too large: {}x{} causes overflow in memory calculation",
            width, height
        );
        log::error!("{}", error_msg);
        return (false, Some(error_msg));
    };

    let mb_needed = bytes_needed / MB_TO_BYTES;

    match procfs::Meminfo::current() {
        Ok(meminfo) => {
            // MemAvailable includes reclaimable cache and is the best estimate of
            // actually available memory for new allocations
            let available_kb = meminfo.mem_available.unwrap_or(0);
            let available_bytes = available_kb * 1024;

            // Maintain system reserve to prevent thrashing and OOM killer
            let min_reserve_bytes = SYSTEM_MEMORY_RESERVE_MB * MB_TO_BYTES;
            let usable_bytes = available_bytes.saturating_sub(min_reserve_bytes);

            if bytes_needed > usable_bytes {
                let available_mb = available_bytes / MB_TO_BYTES;
                let error_msg = format!(
                    "Insufficient memory: need {}MB, available {}MB. Try closing other applications.",
                    mb_needed, available_mb
                );
                log::warn!("{}", error_msg);
                return (false, Some(error_msg));
            }

            (true, None)
        }
        Err(e) => {
            log::warn!("Failed to read /proc/meminfo: {}. Skipping RAM check.", e);
            (true, None)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn check_ram_available(_width: u32, _height: u32) -> (bool, Option<String>) {
    (true, None)
}

pub fn check_memory_available(width: u32, height: u32) -> (bool, Option<String>) {
    if width == 0 || height == 0 {
        let error_msg = format!(
            "Invalid image dimensions: {}x{} (zero dimension)",
            width, height
        );
        log::error!("{}", error_msg);
        return (false, Some(error_msg));
    }

    check_ram_available(width, height)
}

/// Decode a large image asynchronously in a blocking thread pool.
///
/// This function is used for gallery mode where full-resolution images need to be loaded.
/// It uses the full memory budget (GALLERY_MEMORY_LIMIT_MB) since only one image
/// decodes at a time in gallery mode.
pub async fn decode_large_image(
    path: PathBuf,
    target_dimensions: Option<(u32, u32)>,
) -> Option<(PathBuf, u32, u32, Vec<u8>)> {
    tokio::task::spawn_blocking(move || {
        log::info!("Starting async decode of {}", path.display());

        // Use ImageReader with explicit memory limits to avoid "Memory limit exceeded" errors
        // Gallery mode uses the full memory budget since only one image decodes at a time
        match image::ImageReader::open(&path) {
            Ok(reader) => {
                match reader.with_guessed_format() {
                    Ok(mut reader) => {
                        // Note: image crate uses decimal MB (1000^2), not binary MB (1024^2)
                        let mut limits = image::Limits::default();
                        limits.max_alloc = Some(GALLERY_MEMORY_LIMIT_MB * DECIMAL_MB_TO_BYTES);
                        reader.limits(limits);

                        match reader.decode() {
                            Ok(img) => {
                                let rgba = img.into_rgba8();
                                let orig_width = rgba.width();
                                let orig_height = rgba.height();

                                let (final_img, width, height) = if let Some((target_w, target_h)) = target_dimensions {
                                    log::info!(
                                        "Resizing {}x{} -> {}x{} for memory optimization: {}",
                                        orig_width, orig_height, target_w, target_h,
                                        path.display()
                                    );

                                    let resized = image::imageops::resize(
                                        &rgba,
                                        target_w,
                                        target_h,
                                        image::imageops::FilterType::Lanczos3,
                                    );

                                    let resized_w = resized.width();
                                    let resized_h = resized.height();

                                    log::info!(
                                        "Resize complete: {}x{} image now uses ~{} MB instead of ~{} MB",
                                        resized_w, resized_h,
                                        (resized_w as u64 * resized_h as u64 * 4) / MB_TO_BYTES,
                                        (orig_width as u64 * orig_height as u64 * 4) / MB_TO_BYTES
                                    );

                                    (resized, resized_w, resized_h)
                                } else {
                                    log::info!(
                                        "Decoded {}x{} image at full resolution: {}",
                                        orig_width, orig_height,
                                        path.display()
                                    );
                                    (rgba, orig_width, orig_height)
                                };

                                let pixels = final_img.into_raw();
                                Some((path, width, height, pixels))
                            }
                            Err(e) => {
                                log::warn!("Failed to decode {}: {}", path.display(), e);
                                None
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("Failed to guess format for {}: {}", path.display(), e);
                        None
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to open {}: {}", path.display(), e);
                None
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// Manages state and operations for large image decoding in gallery mode
#[derive(Debug, Default)]
pub struct LargeImageManager {
    /// Paths of images currently being decoded
    decoding_images: HashSet<PathBuf>,
    /// Cache of decoded image handles
    decoded_images: HashMap<PathBuf, widget::image::Handle>,
    /// Display dimensions used for each decoded image (for resize detection)
    decoded_display_sizes: HashMap<PathBuf, (u32, u32)>,
    /// Errors encountered during decoding
    decode_errors: HashMap<PathBuf, String>,
    /// Generation counter for each decode to support cancellation.
    /// When a new decode is started for the same path, the generation is incremented.
    /// Only decodes matching the current generation are accepted when they complete.
    decode_generations: HashMap<PathBuf, u64>,
}

impl LargeImageManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_decoding(&self, path: &Path) -> bool {
        self.decoding_images.contains(path)
    }

    pub fn get_decoded(&self, path: &Path) -> Option<&widget::image::Handle> {
        self.decoded_images.get(path)
    }

    pub fn get_error(&self, path: &Path) -> Option<&String> {
        self.decode_errors.get(path)
    }

    /// Store a decoded image if the generation matches (not superseded by newer decode).
    /// Returns true if stored, false if rejected due to generation mismatch.
    pub fn store_decoded_with_generation(
        &mut self,
        path: PathBuf,
        handle: widget::image::Handle,
        display_size: Option<(u32, u32)>,
        generation: u64,
    ) -> bool {
        if let Some(&current_gen) = self.decode_generations.get(&path)
            && generation != current_gen
        {
            log::info!(
                "Discarding outdated decode for {} (generation {} != current {})",
                path.display(),
                generation,
                current_gen
            );
            return false;
        }

        log::info!(
            "Storing decoded image for {} (generation {})",
            path.display(),
            generation
        );

        self.decoded_images.insert(path.clone(), handle);
        if let Some(size) = display_size {
            self.decoded_display_sizes.insert(path.clone(), size);
        }
        self.decoding_images.remove(&path);
        true
    }

    pub fn store_error(&mut self, path: PathBuf, error: String) {
        self.decode_errors.insert(path.clone(), error);
        self.decoding_images.remove(&path);
    }

    pub fn clear_error(&mut self, path: &Path) {
        self.decode_errors.remove(path);
    }

    pub fn clear_cache(&mut self) {
        log::info!(
            "Clearing {} cached images from large image manager",
            self.decoded_images.len()
        );
        self.decoded_images.clear();
    }

    pub fn cache_size(&self) -> usize {
        self.decoded_images.len()
    }

    pub fn cache_is_empty(&self) -> bool {
        self.decoded_images.is_empty()
    }

    /// Check if an image should be re-decoded due to display size increase.
    /// Returns true only if the display size has INCREASED by more than 20% in either dimension.
    /// Does NOT re-decode for smaller sizes (GPU can efficiently downscale).
    pub fn needs_redecode_for_size(
        &self,
        path: &Path,
        new_display_size: Option<(u32, u32)>,
    ) -> bool {
        let Some(new_size) = new_display_size else {
            return false;
        };

        let Some(&old_size) = self.decoded_display_sizes.get(path) else {
            return false;
        };

        const REDECODE_THRESHOLD: f32 = 0.2;

        let width_increase = (new_size.0 as f32 / old_size.0 as f32) - 1.0;
        let height_increase = (new_size.1 as f32 / old_size.1 as f32) - 1.0;

        let needs_redecode =
            width_increase > REDECODE_THRESHOLD || height_increase > REDECODE_THRESHOLD;

        if needs_redecode {
            log::info!(
                "Display size increased significantly for {}: {}x{} -> {}x{} (increase: {:.1}% width, {:.1}% height) - re-decoding at higher resolution",
                path.display(),
                old_size.0,
                old_size.1,
                new_size.0,
                new_size.1,
                width_increase * 100.0,
                height_increase * 100.0
            );
        } else if width_increase < -REDECODE_THRESHOLD || height_increase < -REDECODE_THRESHOLD {
            log::debug!(
                "Display size decreased for {}: {}x{} -> {}x{} (decrease: {:.1}% width, {:.1}% height) - keeping existing higher resolution",
                path.display(),
                old_size.0,
                old_size.1,
                new_size.0,
                new_size.1,
                width_increase * 100.0,
                height_increase * 100.0
            );
        }

        needs_redecode
    }

    /// Attempt to decode a large image, checking memory availability first.
    /// Returns (should_decode, target_dimensions, generation) tuple.
    pub fn try_decode(
        &mut self,
        path: &PathBuf,
        display_dimensions: Option<(u32, u32)>,
    ) -> (bool, Option<(u32, u32)>, u64) {
        self.clear_error(path);
        let is_currently_decoding = self.is_decoding(path);
        let needs_redecode = self.needs_redecode_for_size(path, display_dimensions);

        if is_currently_decoding && !needs_redecode {
            let generation = self.decode_generations.get(path).copied().unwrap_or(0);
            return (false, None, generation);
        }

        if self.get_decoded(path).is_some() && !needs_redecode && !is_currently_decoding {
            let generation = self.decode_generations.get(path).copied().unwrap_or(0);
            return (false, None, generation);
        }

        let Some((width, height)) = get_image_dimensions(path) else {
            self.store_error(path.clone(), "Failed to read image dimensions".to_string());
            return (false, None, 0);
        };

        let target_dimensions = if let Some((display_w, display_h)) = display_dimensions {
            calculate_target_dimensions(width, height, display_w, display_h)
        } else {
            None
        };

        let (check_w, check_h) = target_dimensions.unwrap_or((width, height));
        if !self.ensure_memory_available(path, check_w, check_h) {
            return (false, None, 0);
        }

        // Increment generation counter (cancels any previous decode)
        let generation = self
            .decode_generations
            .entry(path.clone())
            .and_modify(|g| *g += 1)
            .or_insert(1);
        let generation = *generation;

        if is_currently_decoding {
            log::info!(
                "Cancelling previous decode for {} and starting new one (generation {})",
                path.display(),
                generation
            );
        }

        self.decoding_images.insert(path.clone());
        (true, target_dimensions, generation)
    }

    /// Check if sufficient memory is available, clearing cache if needed.
    /// Returns true if memory is available, false otherwise.
    fn ensure_memory_available(&mut self, path: &Path, width: u32, height: u32) -> bool {
        let (has_memory, error_opt) = check_memory_available(width, height);

        if has_memory {
            return true;
        }

        if self.cache_is_empty() {
            if let Some(error_msg) = error_opt {
                self.store_error(path.to_path_buf(), error_msg);
                log::warn!(
                    "Cannot load {}: insufficient memory and cache is empty",
                    path.display()
                );
            }
            return false;
        }

        log::info!(
            "Insufficient memory, clearing {} cached images",
            self.cache_size()
        );
        self.clear_cache();

        let (has_memory_after_clear, error_opt_after) = check_memory_available(width, height);

        if has_memory_after_clear {
            log::info!("Memory available after cache clear, proceeding with decode");
            return true;
        }

        if let Some(error_msg) = error_opt_after {
            self.store_error(path.to_path_buf(), error_msg);
            log::warn!(
                "Cannot load {}: insufficient memory even after cache clear",
                path.display()
            );
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::os::unix::fs::FileExt;

    /// A chunk of a WebP file that states `size` bytes and starts with `data`.
    fn chunk(name: &[u8; 4], size: usize, data: &[u8]) -> Vec<u8> {
        [name, &(size as u32).to_le_bytes(), data].concat()
    }

    /// The first bytes of an extended WebP file of `size` bytes that shows 30x20 pixels.
    fn webp_start(size: usize, flags: u8) -> Vec<u8> {
        let canvas = [flags, 0, 0, 0, 29, 0, 0, 19, 0, 0];
        let header = chunk(b"RIFF", size - 8, b"WEBP");
        [header, chunk(b"VP8X", canvas.len(), &canvas)].concat()
    }

    /// The chunk that holds the pixels of a WebP picture.
    fn webp_pixels() -> Vec<u8> {
        let mut file = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(30, 20)
            .write_to(&mut file, ImageFormat::WebP)
            .unwrap();
        file.into_inner().split_off(12)
    }

    #[test]
    fn a_webp_without_its_last_padding_byte_has_dimensions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.webp");
        let rest = [webp_pixels(), chunk(b"EXIF", 5, b"photo")].concat();
        let start = webp_start(30 + rest.len(), 0x08);
        std::fs::write(&path, [start, rest].concat()).unwrap();
        assert_eq!(image::image_dimensions(&path).unwrap(), (30, 20));
        assert_eq!(get_image_dimensions(&path), Some((30, 20)));
    }

    /// A picture of 30x20 pixels in `format`.
    fn picture(format: ImageFormat) -> Vec<u8> {
        if format == ImageFormat::Dds {
            // No encoder: a header for DXT1, and its blocks of 4x4 pixels in 8 bytes
            let mut data = vec![0; 128 + 8 * 5 * 8];
            data[..4].copy_from_slice(b"DDS ");
            for (at, value) in [
                (4, 124),
                (8, 0x81007),
                (12, 20),
                (16, 30),
                (76, 32),
                (80, 4),
            ] {
                data[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
            }
            data[84..88].copy_from_slice(b"DXT1");
            data[109] = 0x10;
            return data;
        }
        // Each encoder takes some of these
        [
            DynamicImage::new_rgba8(30, 20),
            DynamicImage::new_rgb8(30, 20),
            DynamicImage::new_rgba16(30, 20),
            DynamicImage::new_rgb32f(30, 20),
        ]
        .iter()
        .find_map(|image| {
            let mut file = Cursor::new(Vec::new());
            image.write_to(&mut file, format).ok()?;
            Some(file.into_inner())
        })
        .unwrap_or_else(|| panic!("no picture for {format:?}"))
    }

    /// An XBM or XPM picture in which each of its 20 rows of pixels is `line`.
    fn text_picture(start: &str, line: &str, end: &str) -> Vec<u8> {
        format!("{start}{}{end}", line.repeat(20)).into_bytes()
    }

    /// The name of a file that the image library refuses.
    const REFUSED: &str = "spaceless.xpm";

    /// A name and a picture for each format that the image library can read in the running app,
    /// and for each way that it tells the format.
    fn pictures() -> Vec<(String, Vec<u8>)> {
        // As the toolkit and the app do when it starts
        image_extras::register();
        jxl_image_rs_integration::register_image_decoding_hook();
        heifer::image_crate::register_image_decoder_hooks();
        // Written by ImageMagick, as there is no encoder
        let jxl = [
            0x00, 0x00, 0x00, 0x0c, 0x4a, 0x58, 0x4c, 0x20, 0x0d, 0x0a, 0x87, 0x0a, 0x00, 0x00,
            0x00, 0x14, 0x66, 0x74, 0x79, 0x70, 0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x00,
            0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x09, 0x6a, 0x78, 0x6c, 0x6c, 0x0a, 0x00,
            0x00, 0x00, 0x36, 0x6a, 0x78, 0x6c, 0x63, 0xff, 0x0a, 0x98, 0x40, 0xfc, 0x40, 0x02,
            0x08, 0x04, 0x01, 0x00, 0x84, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0x00, 0xdc, 0x27, 0xc6,
            0x60, 0xf9, 0xf3, 0xf1, 0x0f, 0xb0, 0x17, 0x70, 0x71, 0x0f, 0x8c, 0x82, 0x02, 0x4d,
            0xc7, 0x48, 0x83, 0x2e, 0xd8, 0x71, 0x09, 0xf8, 0x2a, 0x68, 0x69,
        ];
        let xbm = text_picture(
            "#define a_width 30\n#define a_height 20\nstatic unsigned char a_bits[] = {\n",
            "0x01, 0x80, 0xf0, 0x0f,\n",
            "};\n",
        );
        let xpm = |mark: &str| {
            text_picture(
                &format!(
                    "{mark}\nstatic char *a[] = {{\n\"30 20 2 1\",\n\"x c #ff0000\",\n\". c #0000ff\""
                ),
                &format!(",\n\"{}\"", "x.".repeat(15)),
                "};\n",
            )
        };
        let heic = include_bytes!("../samples/photo/small.heic").to_vec();
        let mut other_brand = heic.clone();
        other_brand[8..12].copy_from_slice(b"miaf");
        let mut other_avif_brand = picture(ImageFormat::Avif);
        other_avif_brand[8..12].copy_from_slice(b"miaf");
        let added = [
            ("a.heic", heic.clone()),
            ("a.heif", heic.clone()),
            ("a.hif", heic.clone()),
            ("a.heics", heic.clone()),
            ("a.heifs", heic.clone()),
            ("heic.jpg", heic),
            ("brand.heic", other_brand),
            ("avif.jpg", picture(ImageFormat::Avif)),
            ("a.avis", picture(ImageFormat::Avif)),
            ("brand.avif", other_avif_brand),
            ("a.jxl", jxl.to_vec()),
            ("a.xbm", xbm.clone()),
            ("a.bm", xbm.clone()),
            ("capital.XBM", xbm),
            ("a.xpm", xpm("/* XPM */")),
            ("xpm.png", xpm("/* XPM */")),
            (REFUSED, xpm("/*XPM*/")),
            ("png.xbm", picture(ImageFormat::Png)),
        ];
        let added = added.map(|(name, data)| (name.to_string(), data));
        ImageFormat::all()
            .filter(ImageFormat::reading_enabled)
            .map(|format| {
                let name = format!("a.{}", format.extensions_str()[0]);
                (name, picture(format))
            })
            .chain(added)
            .collect()
    }

    /// The image library's own reader for the file at `path`.
    fn library(path: &Path) -> ImageReader<BufReader<std::fs::File>> {
        let reader = ImageReader::open(path).unwrap();
        reader.with_guessed_format().unwrap()
    }

    #[test]
    fn each_format_added_to_the_library_is_among_the_pictures() {
        let pictures = pictures();
        for ending in [
            "dds", "icns", "ora", "otb", "pcx", "bw", "rgb", "rgba", "iris", "sgi", "wbmp", "xbm",
            "bm", "xpm", "jxl", "heic", "heif", "hif", "heics", "heifs", "avif", "avis",
        ] {
            let name = format!("a.{ending}");
            assert!(
                !decoding_hook_registered(ending.as_ref())
                    || pictures.iter().any(|(picture, _)| *picture == name),
                "{ending}"
            );
        }
    }

    /// Writes `parts` at their offsets to a file of `size` bytes, with holes between them that
    /// take up no space.
    fn write_sparse(path: &Path, size: usize, parts: &[(usize, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        file.set_len(size as u64).unwrap();
        for (offset, data) in parts {
            file.write_all_at(data, *offset as u64).unwrap();
        }
    }

    #[test]
    fn a_picture_of_any_size_has_the_dimensions_that_the_library_reads() {
        const HOLE: usize = MAX_DIMENSIONS_READ as usize + 10_000_000;
        let dir = tempfile::tempdir().unwrap();
        let check = |name: &str, size: usize, parts: &[(usize, &[u8])]| {
            let path = dir.path().join(name);
            write_sparse(&path, size, parts);
            let expected = library(&path).into_dimensions().ok();
            assert_eq!(expected, (name != REFUSED).then_some((30, 20)), "{name}");
            assert_eq!(get_image_dimensions(&path), expected, "{name}");
        };

        for (name, data) in pictures() {
            check(&name, HOLE + data.len(), &[(0, &data)]);
        }

        let mut tiff = picture(ImageFormat::Tiff);
        let directory = u32::from_le_bytes(tiff[4..8].try_into().unwrap()) as usize;
        tiff[4..8].copy_from_slice(&(HOLE as u32).to_le_bytes());
        let at_end = tiff.split_off(directory);
        let size = HOLE + at_end.len();
        check("end.tiff", size, &[(0, &tiff), (HOLE, &at_end)]);

        let pixels = webp_pixels();
        let after_hole = 30 + 8 + HOLE;
        let size = after_hole + pixels.len();
        for (name, flags, large) in [
            ("profile.webp", 0x20, chunk(b"ICCP", HOLE, b"")),
            ("photo.webp", 0x08, chunk(b"EXIF", HOLE, b"")),
        ] {
            let start = [webp_start(size, flags), large].concat();
            check(name, size, &[(0, &start), (after_hole, &pixels)]);
        }

        let frame = [&[0; 16], &pixels[..]].concat();
        let start = [
            webp_start(size + frame.len(), 0x02),
            chunk(b"ANIM", 6, &[0; 6]),
            chunk(b"ANMF", HOLE, &frame),
        ]
        .concat();
        let second = 30 + 14 + 8 + HOLE;
        let end = chunk(b"ANMF", frame.len(), &frame);
        let size = second + end.len();
        check("animated.webp", size, &[(0, &start), (second, &end)]);
    }

    #[test]
    fn a_tiff_that_claims_an_endless_directory_is_not_read_beyond_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tiff");
        // The variant with 64-bit numbers: its directory follows, with that many entries
        let mut header = b"II\x2b\0\x08\0\0\0".to_vec();
        header.extend(16_u64.to_le_bytes());
        header.extend(u64::MAX.to_le_bytes());
        write_sparse(&path, 8 << 40, &[(0, &header)]);
        let mut file = open_for_dimensions(&path).unwrap();
        assert!(read_dimensions(&path, &mut file).is_err());
        // It is the limit that ended it
        assert_eq!(file.left(), 0);
    }

    #[test]
    fn each_frame_of_an_animation_takes_little_reading_for_the_dimensions() {
        const FRAMES: usize = 300;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.webp");
        let mut frame = [&[0; 16], &webp_pixels()[..]].concat();
        frame.resize(10_000, 0);
        let rest = [
            chunk(b"ANIM", 6, &[0; 6]),
            chunk(b"ANMF", frame.len(), &frame).repeat(FRAMES),
        ]
        .concat();
        let start = webp_start(30 + rest.len(), 0x02);
        std::fs::write(&path, [start, rest].concat()).unwrap();
        let mut file = open_for_dimensions(&path).unwrap();
        assert_eq!(read_dimensions(&path, &mut file).unwrap(), (30, 20));
        let read = MAX_DIMENSIONS_READ - file.left();
        assert!(read <= (FRAMES as u64 + 5) * 1024, "{read}");
    }

    /// A TIFF of 200 x `height` grey pixels that stores each row on its own.
    fn tiff_of_rows(height: u32) -> Vec<u8> {
        let pixels = 200 * height;
        let offsets = 8 + pixels;
        let directory = offsets + 8 * height;
        let mut data = b"II\x2a\0".to_vec();
        data.extend(directory.to_le_bytes());
        data.extend((0..pixels).map(|pixel| pixel as u8));
        data.extend((0..height).flat_map(|row| (8 + 200 * row).to_le_bytes()));
        data.extend((0..height).flat_map(|_| 200_u32.to_le_bytes()));
        let entries = [
            (256_u16, 1, 200),
            (257, 1, height),
            (258, 1, 8),
            (259, 1, 1),
            (262, 1, 1),
            (273, height, offsets),
            (277, 1, 1),
            (278, 1, 1),
            (279, height, offsets + 4 * height),
        ];
        data.extend((entries.len() as u16).to_le_bytes());
        for (tag, count, value) in entries {
            data.extend(tag.to_le_bytes());
            data.extend(4_u16.to_le_bytes());
            data.extend(count.to_le_bytes());
            data.extend(value.to_le_bytes());
        }
        data.extend([0; 4]);
        data
    }

    #[test]
    fn a_picture_is_decoded_as_the_library_decodes_it() {
        let dir = tempfile::tempdir().unwrap();
        let rows = ("rows.tiff".to_string(), tiff_of_rows(5000));
        for (name, data) in pictures().into_iter().chain([rows]) {
            let path = dir.path().join(&name);
            std::fs::write(&path, &data).unwrap();
            let decode = |limits| decode_image(&path, data.len() as u64, limits);
            let expected = library(&path).decode().ok();
            assert_eq!(expected.is_none(), name == REFUSED, "{name}");
            assert_eq!(decode(Limits::default()).ok(), expected, "{name}");

            let mut limits = Limits::default();
            limits.max_alloc = Some(500);
            assert!(decode(limits).is_err(), "{name} takes more memory");
        }
    }
}
