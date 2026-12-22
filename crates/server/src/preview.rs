use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use std::borrow::Cow;
use std::io::Cursor;

pub const MAX_IMAGE_EDGE: u32 = 2576;
pub const MAX_IMAGE_BASE64: usize = 5 * 1024 * 1024;
pub const TEXT_PREVIEW_BYTES: usize = 20 * 1024;
const MAX_DECODE_EDGE: u32 = 16_384;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
const JPEG_QUALITY: u8 = 85;
const PASS_THROUGH: [(&str, ImageFormat); 4] = [
    ("image/png", ImageFormat::Png),
    ("image/jpeg", ImageFormat::Jpeg),
    ("image/gif", ImageFormat::Gif),
    ("image/webp", ImageFormat::WebP),
];

#[derive(Debug)]
pub struct Image {
    pub data: Vec<u8>,
    pub mime: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TextPreview {
    pub text: String,
    pub cut: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("cannot prepare the image: {0}")]
    Image(#[from] image::ImageError),
    #[error("the image is larger than {MAX_DECODE_EDGE} px on a side")]
    TooLarge,
}

fn reader(bytes: &[u8]) -> ImageReader<Cursor<&[u8]>> {
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.limits(limits);
    reader
}

fn checked_dimensions(
    mut reader: ImageReader<Cursor<&[u8]>>,
    format: Option<ImageFormat>,
) -> Result<(u32, u32), PreviewError> {
    if let Some(format) = format {
        reader.set_format(format);
    }
    let (width, height) = reader.into_dimensions().map_err(|error| match error {
        image::ImageError::Limits(_) => PreviewError::TooLarge,
        other => PreviewError::Image(other),
    })?;
    if width.max(height) > MAX_DECODE_EDGE {
        return Err(PreviewError::TooLarge);
    }
    Ok((width, height))
}

fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

fn fits(bytes: usize) -> bool {
    base64_len(bytes) <= MAX_IMAGE_BASE64
}

fn unchanged(bytes: &[u8], mime: &str) -> Result<Option<Image>, PreviewError> {
    let Some((mime, format)) = PASS_THROUGH
        .iter()
        .find(|(known, _)| *known == mime.to_ascii_lowercase())
    else {
        return Ok(None);
    };
    if !fits(bytes.len()) {
        return Ok(None);
    }
    let (width, height) = match checked_dimensions(reader(bytes), Some(*format)) {
        Ok(dimensions) => dimensions,
        Err(PreviewError::TooLarge) => return Err(PreviewError::TooLarge),
        Err(PreviewError::Image(_)) => return Ok(None),
    };
    if width.max(height) > MAX_IMAGE_EDGE {
        return Ok(None);
    }
    Ok(Some(Image {
        data: bytes.to_vec(),
        mime,
    }))
}

fn scaled(image: &DynamicImage, edge: u32) -> Cow<'_, DynamicImage> {
    if image.width().max(image.height()) <= edge {
        return Cow::Borrowed(image);
    }
    Cow::Owned(image.resize(edge, edge, FilterType::Lanczos3))
}

fn png(image: &DynamicImage) -> Result<Vec<u8>, PreviewError> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

fn jpeg(image: &DynamicImage) -> Result<Vec<u8>, PreviewError> {
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    image.to_rgb8().write_with_encoder(encoder)?;
    Ok(out)
}

pub fn image(bytes: &[u8], mime: &str) -> Result<Image, PreviewError> {
    if let Some(image) = unchanged(bytes, mime)? {
        return Ok(image);
    }
    let guessed = reader(bytes)
        .with_guessed_format()
        .map_err(image::ImageError::IoError)?;
    let format = guessed.format();
    checked_dimensions(reader(bytes), format)?;
    let decoded = guessed.decode()?;
    let mut edge = decoded.width().max(decoded.height()).min(MAX_IMAGE_EDGE);
    let as_png = png(&scaled(&decoded, edge))?;
    if fits(as_png.len()) {
        return Ok(Image {
            data: as_png,
            mime: "image/png",
        });
    }
    loop {
        let data = jpeg(&scaled(&decoded, edge))?;
        if fits(data.len()) || edge <= 1 {
            return Ok(Image {
                data,
                mime: "image/jpeg",
            });
        }
        edge = (edge / 2).max(1);
    }
}

pub fn text(bytes: &[u8]) -> TextPreview {
    let cut = bytes.len() > TEXT_PREVIEW_BYTES;
    let head = &bytes[..bytes.len().min(TEXT_PREVIEW_BYTES)];
    let text = match std::str::from_utf8(head) {
        Ok(text) => text.to_string(),
        Err(error) if cut && error.error_len().is_none() => {
            String::from_utf8_lossy(&head[..error.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(head).into_owned(),
    };
    TextPreview { text, cut }
}

pub fn encode(data: &[u8]) -> String {
    STANDARD.encode(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn solid(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, Rgb([10, 120, 200]));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn noise(width: u32, height: u32) -> Vec<u8> {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let image = RgbImage::from_fn(width, height, |_, _| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bytes = state.to_be_bytes();
            Rgb([bytes[0], bytes[1], bytes[2]])
        });
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn size_of(bytes: &[u8]) -> (u32, u32) {
        let decoded = image::load_from_memory(bytes).unwrap();
        (decoded.width(), decoded.height())
    }

    #[test]
    fn small_png_passes_through() {
        let original = solid(100, 80, ImageFormat::Png);

        let shown = image(&original, "image/png").unwrap();

        assert_eq!(shown.mime, "image/png");
        assert_eq!(shown.data, original);
    }

    #[test]
    fn large_png_is_scaled_to_2576() {
        let original = solid(4000, 3000, ImageFormat::Png);

        let shown = image(&original, "image/png").unwrap();

        assert_eq!(shown.mime, "image/png");
        assert_eq!(size_of(&shown.data), (2576, 1932));
    }

    #[test]
    fn huge_photo_fits_base64_limit() {
        let original = noise(6000, 4000);

        let shown = image(&original, "image/png").unwrap();

        assert!(base64_len(shown.data.len()) <= MAX_IMAGE_BASE64);
        assert_eq!(shown.mime, "image/jpeg");
        assert!(size_of(&shown.data).0 <= MAX_IMAGE_EDGE);
    }

    #[test]
    fn png_labelled_jpeg_is_decoded() {
        let original = solid(100, 80, ImageFormat::Png);

        let shown = image(&original, "image/jpeg").unwrap();

        assert_eq!(shown.mime, "image/png");
        assert_eq!(size_of(&shown.data), (100, 80));
    }

    #[test]
    fn bmp_becomes_png() {
        let original = solid(64, 48, ImageFormat::Bmp);

        let shown = image(&original, "image/bmp").unwrap();

        assert_eq!(shown.mime, "image/png");
        assert_eq!(size_of(&shown.data), (64, 48));
    }

    fn declaring(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut header = Vec::new();
        header.extend_from_slice(&width.to_be_bytes());
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut chunk = b"IHDR".to_vec();
        chunk.extend_from_slice(&header);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(&chunk);
        bytes.extend_from_slice(&crc32(&chunk).to_be_bytes());
        bytes
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffff_u32;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn huge_declared_dimensions_are_refused() {
        let bytes = declaring(100_000, 100_000);

        assert!(matches!(
            image(&bytes, "image/png"),
            Err(PreviewError::TooLarge)
        ));
        assert!(matches!(
            image(&bytes, "image/bmp"),
            Err(PreviewError::TooLarge)
        ));
    }

    #[test]
    fn undecodable_bytes_are_refused() {
        assert!(image(b"not an image", "image/png").is_err());
    }

    #[test]
    fn text_cut_respects_char_boundary() {
        let euros = "€".repeat(10_000);

        let preview = text(euros.as_bytes());

        assert!(preview.cut);
        assert_eq!(preview.text.len(), 20_478);
        assert!(preview.text.chars().all(|letter| letter == '€'));
    }

    #[test]
    fn short_text_is_whole() {
        let preview = text("hello".as_bytes());

        assert_eq!(
            preview,
            TextPreview {
                text: "hello".to_string(),
                cut: false
            }
        );
    }
}
