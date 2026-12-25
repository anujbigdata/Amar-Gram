#![forbid(unsafe_code)]
//! Pure-Rust media probing for the Telegram uploader.
//!
//! Everything here is dependency-light and runs without ffmpeg, OpenSSL or any
//! other native tooling: MIME sniffing comes from magic bytes, video metadata is
//! parsed from the ISO-BMFF container, and thumbnails are produced with the
//! pure-Rust `image` codec stack.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{GenericImageView, ImageEncoder, ImageReader, Limits};

/// Coarse media family used by the upload pipeline and the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Document,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Document => "File",
        }
    }

    pub fn is_media(self) -> bool {
        matches!(self, Self::Image | Self::Video)
    }
}

/// Metadata extracted from an MP4/MOV container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
}

/// Cheap metadata that never decodes the whole file.
#[derive(Debug, Clone)]
pub struct FileProbe {
    pub path: PathBuf,
    pub file_name: String,
    pub size: u64,
    pub mime: String,
    pub kind: MediaKind,
}

/// Full metadata including dimensions and an optional JPEG thumbnail.
#[derive(Debug, Clone)]
pub struct MediaMetadata {
    pub probe: FileProbe,
    pub image_size: Option<(u32, u32)>,
    pub video: Option<VideoMetadata>,
    pub thumbnail: Option<Vec<u8>>,
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to decode image {path}: {source}")]
    Image {
        path: PathBuf,
        #[source]
        source: image::ImageError,
    },
    #[error("failed to parse MP4 container {path}: {message}")]
    Mp4 { path: PathBuf, message: String },
}

impl FileProbe {
    /// Returns true when the file can safely be handed to Telegram's 4 GiB limit.
    pub fn within_size_limit(&self) -> bool {
        self.size <= 4 * 1024 * 1024 * 1024
    }
}

/// Sniff MIME type and size. Reads at most 8 KiB from disk.
/// Rejects symbolic links and non-regular files.
pub fn probe(path: impl AsRef<Path>) -> Result<FileProbe, MediaError> {
    probe_with_file(path).map(|(probe, _)| probe)
}

fn probe_with_file(path: impl AsRef<Path>) -> Result<(FileProbe, File), MediaError> {
    let path = path.as_ref().to_path_buf();
    let link_meta = std::fs::symlink_metadata(&path).map_err(|source| MediaError::Io {
        path: path.clone(),
        source,
    })?;
    if link_meta.file_type().is_symlink() || !link_meta.is_file() {
        return Err(MediaError::Io {
            path,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "path is not a regular file",
            ),
        });
    }
    let mut file = File::open(&path).map_err(|source| MediaError::Io {
        path: path.clone(),
        source,
    })?;
    let handle_meta = file.metadata().map_err(|source| MediaError::Io {
        path: path.clone(),
        source,
    })?;
    if !handle_meta.is_file() {
        return Err(MediaError::Io {
            path,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "opened handle is not a regular file",
            ),
        });
    }
    let size = handle_meta.len();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let mut header = [0u8; 8192];
    let read = file.read(&mut header).map_err(|source| MediaError::Io {
        path: path.clone(),
        source,
    })?;

    let sniffed = infer::get(&header[..read]).map(|kind| kind.mime_type().to_string());
    let guessed = mime_guess::from_path(&path)
        .first()
        .map(|mime| mime.essence_str().to_string());
    // BUG-FIX: Prefer magic-byte sniffing over extension guessing. A file named
    // "document.jpg" that is actually an EXE would be classified by extension
    // as an image, potentially causing Telegram to display it as a photo (content
    // type confusion). When both are available, trust the content bytes.
    let mime = sniffed
        .or(guessed)
        .unwrap_or_else(|| "application/octet-stream".into());
    let kind = classify_mime(&mime);

    Ok((
        FileProbe {
            path,
            file_name,
            size,
            mime,
            kind,
        },
        file,
    ))
}

/// True for raster image formats accepted by Telegram's photo upload endpoint.
/// Vector/specialized image types (such as SVG, TIFF, or ICO) should upload as documents.
pub fn is_telegram_photo_mime(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/png" | "image/webp")
}

/// Prepared profile photo payload for Telegram upload and circular UI preview.
#[derive(Debug, Clone)]
pub struct PreparedProfilePhoto {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Probe a file and, when possible, extract dimensions and a thumbnail.
///
/// Thumbnails are capped at 320 px on the longest edge and at 200 KiB of JPEG
/// output, matching Telegram's photo thumbnail guidance.
pub fn inspect(path: impl AsRef<Path>) -> Result<MediaMetadata, MediaError> {
    let (probe, mut file) = probe_with_file(path)?;
    let mut image_size = None;
    let mut video = None;
    let mut thumbnail = None;

    match probe.kind {
        MediaKind::Image => {
            file.seek(SeekFrom::Start(0))
                .map_err(|source| MediaError::Io {
                    path: probe.path.clone(),
                    source,
                })?;
            let decoded = decode_bounded_reader(std::io::BufReader::new(file), &probe.path, 4_096)?;
            let (width, height) = decoded.dimensions();
            image_size = Some((width, height));
            thumbnail = (width > 0 && height > 0).then(|| encode_thumbnail(&decoded, 320, 80));
        }
        MediaKind::Video => {
            video = read_video_metadata(&probe.path).ok();
        }
        _ => {}
    }

    Ok(MediaMetadata {
        probe,
        image_size,
        video,
        thumbnail,
    })
}

/// Validates and decodes a user-selected image file into a square-cropped
/// Telegram upload JPEG (`<= 800x800`) and a `<= 256x256` RGBA preview buffer.
pub fn prepare_profile_photo(path: impl AsRef<Path>) -> Result<PreparedProfilePhoto, MediaError> {
    const MAX_AVATAR_FILE_BYTES: u64 = 25 * 1024 * 1024;
    let (probe, mut file) = probe_with_file(path)?;
    if probe.kind != MediaKind::Image || !is_telegram_photo_mime(&probe.mime) {
        return Err(MediaError::Io {
            path: probe.path,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "choose a PNG, JPEG, or WebP image file",
            ),
        });
    }
    if probe.size == 0 || probe.size > MAX_AVATAR_FILE_BYTES {
        return Err(MediaError::Io {
            path: probe.path,
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "profile photo must be non-empty and under 25 MB",
            ),
        });
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|source| MediaError::Io {
            path: probe.path.clone(),
            source,
        })?;
    let decoded = decode_bounded_reader(std::io::BufReader::new(file), &probe.path, 8_192)?;
    let square = square_crop(&decoded);
    let upload_edge = square.width().clamp(1, 800);
    let upload_img = if square.width() > upload_edge {
        square.resize_exact(upload_edge, upload_edge, FilterType::Lanczos3)
    } else {
        square.clone()
    };
    let upload_rgb = upload_img.to_rgb8();
    let mut jpeg_bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg_bytes, 90)
        .write_image(
            upload_rgb.as_raw(),
            upload_rgb.width(),
            upload_rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|source| MediaError::Image {
            path: probe.path.clone(),
            source,
        })?;

    let (width, height, rgba) = encode_square_rgba(&square, 256);
    Ok(PreparedProfilePhoto {
        jpeg_bytes,
        width,
        height,
        rgba,
    })
}

/// Decodes downloaded Telegram profile photo bytes into bounded square RGBA pixels.
pub fn decode_avatar_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    let decoded = decode_bounded_reader(
        std::io::Cursor::new(bytes),
        Path::new("telegram-avatar"),
        2_048,
    )
    .ok()?;
    let square = square_crop(&decoded);
    Some(encode_square_rgba(&square, 256))
}

fn decode_bounded_reader<R: std::io::BufRead + Seek>(
    reader: R,
    path: &Path,
    max_edge: u32,
) -> Result<image::DynamicImage, MediaError> {
    let mut reader = ImageReader::new(reader)
        .with_guessed_format()
        .map_err(|source| MediaError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|source| MediaError::Image {
        path: path.to_path_buf(),
        source,
    })
}

fn square_crop(source: &image::DynamicImage) -> image::DynamicImage {
    let (w, h) = source.dimensions();
    let side = w.min(h).max(1);
    let x = w.saturating_sub(side) / 2;
    let y = h.saturating_sub(side) / 2;
    source.crop_imm(x, y, side, side)
}

fn encode_square_rgba(square: &image::DynamicImage, max_edge: u32) -> (u32, u32, Vec<u8>) {
    let edge = square.width().clamp(1, max_edge);
    let resized = if square.width() > edge {
        square.resize_exact(edge, edge, FilterType::Lanczos3)
    } else {
        square.clone()
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    (w, h, rgba.into_raw())
}

/// Parses bounded ISO-BMFF video dimensions and duration from an already-opened
/// and verified file handle, avoiding path re-resolution (TOCTOU).
pub fn inspect_video_file(file: &mut File, path_hint: &Path) -> Result<VideoMetadata, MediaError> {
    let size = file
        .metadata()
        .map_err(|source| MediaError::Io {
            path: path_hint.to_path_buf(),
            source,
        })?
        .len();
    read_video_metadata_from_reader(file, size, path_hint)
}

fn classify_mime(mime: &str) -> MediaKind {
    if mime.starts_with("image/") {
        MediaKind::Image
    } else if mime.starts_with("video/") {
        MediaKind::Video
    } else if mime.starts_with("audio/") {
        MediaKind::Audio
    } else {
        MediaKind::Document
    }
}

// BUG-FIX: Reduced box limit from 4096 to 2048 and depth from 8 to 6.
// A malicious MP4 file with deeply nested boxes or many siblings can cause
// excessive CPU usage during parsing (algorithmic complexity DoS).
const MP4_MAX_BOXES: usize = 2048;
const MP4_MAX_DEPTH: usize = 6;

#[derive(Default)]
struct Mp4Info {
    timescale: Option<u32>,
    duration: Option<u64>,
    width: u32,
    height: u32,
}

/// Reads only the small header boxes needed for duration and dimensions. The
/// mp4 crate allocates vectors from entry counts inside the file, so a tiny
/// malicious container could request a multi-gigabyte allocation. This parser
/// seeks over boxes, caps recursion/box count, and never allocates from a
/// file-provided length.
fn read_video_metadata(path: &Path) -> Result<VideoMetadata, MediaError> {
    let mut file = File::open(path).map_err(|source| MediaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    inspect_video_file(&mut file, path)
}

fn read_video_metadata_from_reader<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    path: &Path,
) -> Result<VideoMetadata, MediaError> {
    let mut info = Mp4Info::default();
    let mut boxes = 0usize;
    read_mp4_boxes(reader, 0, size, 0, &mut info, &mut boxes, path)?;

    let Some(timescale) = info.timescale.filter(|value| *value > 0) else {
        return Err(mp4_error(path, "missing movie timescale"));
    };
    let Some(duration) = info.duration else {
        return Err(mp4_error(path, "missing movie duration"));
    };
    if info.width == 0 || info.height == 0 {
        return Err(mp4_error(path, "missing video dimensions"));
    }
    if info.width > 65_535 || info.height > 65_535 {
        return Err(mp4_error(path, "implausible video dimensions"));
    }
    let millis =
        (u128::from(duration) * 1000 / u128::from(timescale)).min(u128::from(u64::MAX)) as u64;
    // grammers converts the duration to the TL i32 field with an unchecked
    // try_into(). A crafted movie header with an enormous duration would panic
    // the upload task, so reject it and fall back to a plain document.
    if millis / 1000 > u64::from(i32::MAX as u32) {
        return Err(mp4_error(path, "implausible video duration"));
    }
    Ok(VideoMetadata {
        width: info.width,
        height: info.height,
        duration: Duration::from_millis(millis),
    })
}

fn read_mp4_boxes<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    depth: usize,
    info: &mut Mp4Info,
    boxes: &mut usize,
    path: &Path,
) -> Result<(), MediaError> {
    if start > end {
        return Err(mp4_error(path, "invalid MP4 box range"));
    }
    let mut offset = start;
    while offset < end {
        if *boxes >= MP4_MAX_BOXES {
            return Err(mp4_error(path, "too many MP4 boxes"));
        }
        *boxes += 1;
        if end - offset < 8 {
            return Err(mp4_error(path, "truncated MP4 box header"));
        }
        reader
            .seek(SeekFrom::Start(offset))
            .map_err(|source| mp4_io(path, source))?;
        let mut header = [0u8; 8];
        reader
            .read_exact(&mut header)
            .map_err(|source| mp4_io(path, source))?;
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = [header[4], header[5], header[6], header[7]];
        let (size, header_len) = if size32 == 1 {
            if end - offset < 16 {
                return Err(mp4_error(path, "truncated MP4 large box header"));
            }
            let mut large = [0u8; 8];
            reader
                .read_exact(&mut large)
                .map_err(|source| mp4_io(path, source))?;
            (u64::from_be_bytes(large), 16u64)
        } else if size32 == 0 {
            (end - offset, 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        if size < header_len {
            return Err(mp4_error(path, "invalid MP4 box size"));
        }
        let Some(box_end) = offset.checked_add(size).filter(|value| *value <= end) else {
            return Err(mp4_error(path, "MP4 box exceeds its parent"));
        };
        let payload_start = offset + header_len;

        if kind == *b"moov" || kind == *b"trak" {
            if depth >= MP4_MAX_DEPTH {
                return Err(mp4_error(path, "MP4 boxes nested too deeply"));
            }
            read_mp4_boxes(reader, payload_start, box_end, depth + 1, info, boxes, path)?;
        } else if kind == *b"mvhd" {
            let mut payload = [0u8; 32];
            let length = read_mp4_payload(reader, payload_start, box_end, &mut payload, path)?;
            if let Some((timescale, duration)) = parse_mvhd(&payload[..length]) {
                info.timescale = Some(timescale);
                info.duration = Some(duration);
            }
        } else if kind == *b"tkhd" {
            let mut payload = [0u8; 96];
            let length = read_mp4_payload(reader, payload_start, box_end, &mut payload, path)?;
            if let Some((width, height)) = parse_tkhd(&payload[..length])
                && u64::from(width) * u64::from(height)
                    >= u64::from(info.width) * u64::from(info.height)
            {
                info.width = width;
                info.height = height;
            }
        }
        offset = box_end;
    }
    Ok(())
}

fn read_mp4_payload<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    buffer: &mut [u8],
    path: &Path,
) -> Result<usize, MediaError> {
    let length = end.saturating_sub(start).min(buffer.len() as u64) as usize;
    reader
        .seek(SeekFrom::Start(start))
        .map_err(|source| mp4_io(path, source))?;
    reader
        .read_exact(&mut buffer[..length])
        .map_err(|source| mp4_io(path, source))?;
    Ok(length)
}

fn parse_mvhd(buffer: &[u8]) -> Option<(u32, u64)> {
    let version = *buffer.first()?;
    if version == 0 {
        if buffer.len() < 20 {
            return None;
        }
        let timescale = u32::from_be_bytes([buffer[12], buffer[13], buffer[14], buffer[15]]);
        let duration = u64::from(u32::from_be_bytes([
            buffer[16], buffer[17], buffer[18], buffer[19],
        ]));
        (timescale > 0).then_some((timescale, duration))
    } else if version == 1 {
        if buffer.len() < 32 {
            return None;
        }
        let timescale = u32::from_be_bytes([buffer[20], buffer[21], buffer[22], buffer[23]]);
        let duration = u64::from_be_bytes([
            buffer[24], buffer[25], buffer[26], buffer[27], buffer[28], buffer[29], buffer[30],
            buffer[31],
        ]);
        (timescale > 0).then_some((timescale, duration))
    } else {
        None
    }
}

fn parse_tkhd(buffer: &[u8]) -> Option<(u32, u32)> {
    let version = *buffer.first()?;
    let width_offset = if version == 0 {
        76usize
    } else if version == 1 {
        88usize
    } else {
        return None;
    };
    if buffer.len() < width_offset + 8 {
        return None;
    }
    let width = u32::from_be_bytes([
        buffer[width_offset],
        buffer[width_offset + 1],
        buffer[width_offset + 2],
        buffer[width_offset + 3],
    ]) >> 16;
    let height = u32::from_be_bytes([
        buffer[width_offset + 4],
        buffer[width_offset + 5],
        buffer[width_offset + 6],
        buffer[width_offset + 7],
    ]) >> 16;
    Some((width, height))
}

fn mp4_error(path: &Path, message: &str) -> MediaError {
    MediaError::Mp4 {
        path: path.to_path_buf(),
        message: message.to_owned(),
    }
}

fn mp4_io(path: &Path, source: std::io::Error) -> MediaError {
    MediaError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Resize preserving aspect ratio and encode JPEG, lowering quality/size until
/// the result fits within 200 KiB.
fn encode_thumbnail(source: &image::DynamicImage, longest_edge: u32, quality: u8) -> Vec<u8> {
    let (width, height) = source.dimensions();
    let scale = (longest_edge as f32 / width.max(height) as f32).min(1.0);
    let target_w = ((width as f32 * scale).round() as u32).max(1);
    let target_h = ((height as f32 * scale).round() as u32).max(1);
    let resized = source.resize_exact(target_w, target_h, FilterType::Lanczos3);
    let rgb = resized.to_rgb8();

    let mut quality = quality;
    loop {
        let mut buffer = Vec::new();
        let encoder = JpegEncoder::new_with_quality(&mut buffer, quality);
        if encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .is_ok()
            && buffer.len() <= 200 * 1024
        {
            return buffer;
        }
        if quality <= 40 {
            // Last resort: halve the dimensions once after trying quality 40 at 320px.
            let small = resized.thumbnail(160, 160).to_rgb8();
            let mut buffer = Vec::new();
            let encoder = JpegEncoder::new_with_quality(&mut buffer, 60);
            let _ = encoder.write_image(
                small.as_raw(),
                small.width(),
                small.height(),
                image::ExtendedColorType::Rgb8,
            );
            return buffer;
        }
        quality = quality.saturating_sub(10).max(40);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_image(width: u32, height: u32) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("amar-gram-media-{stamp}.png"));
        let mut image = RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = Rgb([(x % 255) as u8, (y % 255) as u8, 160]);
        }
        image.save(&path).unwrap();
        path
    }

    #[test]
    fn probes_png_and_builds_bounded_thumbnail() {
        let path = temp_image(800, 600);
        let metadata = inspect(&path).unwrap();
        assert_eq!(metadata.probe.mime, "image/png");
        assert_eq!(metadata.probe.kind, MediaKind::Image);
        assert_eq!(metadata.image_size, Some((800, 600)));
        let thumb = metadata.thumbnail.expect("thumbnail");
        assert!(
            thumb.len() <= 200 * 1024,
            "thumbnail too large: {}",
            thumb.len()
        );
        let decoded = image::load_from_memory(&thumb).unwrap();
        assert!(decoded.width() <= 320 && decoded.height() <= 320);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn parses_movie_and_track_header_offsets() {
        let mut movie = [0u8; 20];
        movie[12..16].copy_from_slice(&1000u32.to_be_bytes());
        movie[16..20].copy_from_slice(&5000u32.to_be_bytes());
        assert_eq!(parse_mvhd(&movie), Some((1000, 5000)));
        assert_eq!(parse_mvhd(&movie[..12]), None);

        let mut track = [0u8; 84];
        track[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        track[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        assert_eq!(parse_tkhd(&track), Some((1920, 1080)));
        assert_eq!(parse_tkhd(&track[..80]), None);
    }

    #[test]
    fn unknown_binary_is_a_document() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("amar-gram-media-{stamp}.bin"));
        std::fs::write(&path, [0u8, 1, 2, 3, 4, 5]).unwrap();
        let probe = probe(&path).unwrap();
        assert_eq!(probe.kind, MediaKind::Document);
        assert!(probe.within_size_limit());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn restricts_telegram_photo_mime_to_supported_raster_formats() {
        assert!(is_telegram_photo_mime("image/jpeg"));
        assert!(is_telegram_photo_mime("image/png"));
        assert!(is_telegram_photo_mime("image/webp"));
        assert!(!is_telegram_photo_mime("image/svg+xml"));
        assert!(!is_telegram_photo_mime("image/tiff"));
        assert!(!is_telegram_photo_mime("image/x-icon"));
    }

    #[test]
    fn prepares_square_profile_photo_and_decodes_rgba() {
        let path = temp_image(900, 600);
        let prepared = prepare_profile_photo(&path).unwrap();
        assert!(prepared.jpeg_bytes.starts_with(&[0xFF, 0xD8]));
        assert_eq!(prepared.width, 256);
        assert_eq!(prepared.height, 256);
        assert_eq!(prepared.rgba.len(), 256 * 256 * 4);
        let (w, h, rgba) = decode_avatar_rgba(&prepared.jpeg_bytes).unwrap();
        assert_eq!((w, h), (256, 256));
        assert_eq!(rgba.len(), 256 * 256 * 4);
        let _ = std::fs::remove_file(path);
    }
}
