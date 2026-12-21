use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader};
use std::io::Cursor;

pub const MAX_IMAGE_EDGE: u32 = 2576;
pub const MAX_IMAGE_BASE64: usize = 5 * 1024 * 1024;
pub const TEXT_PREVIEW_BYTES: usize = 20 * 1024;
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
#[error("cannot prepare the image: {0}")]
pub struct PreviewError(#[from] image::ImageError);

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
    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.set_format(*format);
    let (width, height) = reader.into_dimensions()?;
    if width.max(height) > MAX_IMAGE_EDGE {
        return Ok(None);
    }
    Ok(Some(Image {
        data: bytes.to_vec(),
        mime,
    }))
}

fn scaled(image: DynamicImage, edge: u32) -> DynamicImage {
    if image.width().max(image.height()) <= edge {
        return image;
    }
    image.resize(edge, edge, FilterType::Lanczos3)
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
    let decoded = image::load_from_memory(bytes)?;
    let mut edge = decoded.width().max(decoded.height()).min(MAX_IMAGE_EDGE);
    let first = scaled(decoded.clone(), edge);
    let as_png = png(&first)?;
    if fits(as_png.len()) {
        return Ok(Image {
            data: as_png,
            mime: "image/png",
        });
    }
    loop {
        let data = jpeg(&scaled(decoded.clone(), edge))?;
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
    fn bmp_becomes_png() {
        let original = solid(64, 48, ImageFormat::Bmp);

        let shown = image(&original, "image/bmp").unwrap();

        assert_eq!(shown.mime, "image/png");
        assert_eq!(size_of(&shown.data), (64, 48));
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
