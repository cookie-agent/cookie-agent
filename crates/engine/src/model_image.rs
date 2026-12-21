//! The copy of an image a model is sent (`docs/site/specs/image-limits.md`).
//!
//! An image whose longer side is over [`MAX_EDGE`] pixels, or whose file is
//! over [`MAX_BYTES`], is scaled down once. The session tree keeps the copy
//! beside its blobs ([`crate::runtime::artifacts`]), so every later request
//! sends the same bytes and the prompt cache, and the reasoning a provider
//! binds to it, stay valid. The original stays as it was, for the user and
//! for `read_artifact`. An image this build cannot read is sent as it is,
//! and the provider decides.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType};

/// The longest side of an image a model is sent, in pixels: what Codex,
/// opencode, and pi send, and within the stricter size Anthropic asks of
/// each image in a request of more than 20.
pub(crate) const MAX_EDGE: u32 = 2_000;
/// The most bytes of an image a model is sent: 5 MB of base64, the least
/// any provider takes (Bedrock).
pub(crate) const MAX_BYTES: u64 = 15 * 1024 * 1024 / 4;
/// The shortest longer side a copy is scaled to while it is still too
/// large; below it, the image is sent as it is.
const MIN_EDGE: u32 = 256;
/// The widest and tallest image decoded.
const MAX_SOURCE_EDGE: u32 = 16_384;
/// The most memory one decode may take.
const MAX_DECODE_BYTES: u64 = 512 * 1024 * 1024;
/// A JPEG copy's quality.
const JPEG_QUALITY: u8 = 85;

/// The media types a copy is made of.
const SHRINKABLE: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// A copy of an image, and its media type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModelImage {
    pub(crate) bytes: Vec<u8>,
    pub(crate) format: CopyFormat,
}

/// How a copy is encoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyFormat {
    Png,
    Jpeg,
}

impl CopyFormat {
    pub(crate) const ALL: [Self; 2] = [Self::Png, Self::Jpeg];

    pub(crate) const fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    pub(crate) const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// Whether an image of `media_type` in `bytes` is sent as a copy: its file
/// is over [`MAX_BYTES`], or its longer side over [`MAX_EDGE`]. Reading the
/// size takes only the image's header.
pub(crate) fn needs_copy(media_type: &str, bytes: &[u8]) -> bool {
    if !SHRINKABLE.contains(&media_type) {
        return false;
    }
    if bytes.len() as u64 > MAX_BYTES {
        return true;
    }
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .is_some_and(|(width, height)| width.max(height) > MAX_EDGE)
}

/// The copy a model is sent of the image in `bytes`: scaled so its longer
/// side is at most [`MAX_EDGE`], kept as a JPEG when it was one and as a PNG
/// otherwise, then, while it is over [`MAX_BYTES`], as a JPEG when it has no
/// transparent pixel, and smaller by a quarter each step. `None` when the
/// image does not decode or is still too large at [`MIN_EDGE`].
///
/// It is a pure function of `bytes`, so the same image always gives the
/// same copy with this build.
pub(crate) fn make_copy(bytes: &[u8]) -> Option<ModelImage> {
    copy_within(bytes, MAX_EDGE, MAX_BYTES)
}

/// [`make_copy`] for a longest side of `max_edge` and `max_bytes`.
fn copy_within(bytes: &[u8], max_edge: u32, max_bytes: u64) -> Option<ModelImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let source = reader.format();
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_EDGE);
    limits.max_image_height = Some(MAX_SOURCE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // Reserve the output buffer as ImageReader::decode does.
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().ok()?;
    let image = DynamicImage::from_decoder(decoder).ok()?;
    let first = if source == Some(ImageFormat::Jpeg) {
        CopyFormat::Jpeg
    } else {
        CopyFormat::Png
    };
    let opaque =
        !image.color().has_alpha() || image.to_rgba8().pixels().all(|pixel| pixel.0[3] == u8::MAX);
    let mut edge = max_edge.min(image.width().max(image.height()));
    loop {
        let mut scaled = if image.width().max(image.height()) > edge {
            image.resize(edge, edge, FilterType::CatmullRom)
        } else {
            image.clone()
        };
        scaled.apply_orientation(orientation);
        for format in [first, CopyFormat::Jpeg] {
            if format == CopyFormat::Jpeg && first == CopyFormat::Png && !opaque {
                continue;
            }
            let encoded = encode(&scaled, format)?;
            if encoded.len() as u64 <= max_bytes {
                return Some(ModelImage {
                    bytes: encoded,
                    format,
                });
            }
            if format == first && first == CopyFormat::Jpeg {
                break;
            }
        }
        if edge <= MIN_EDGE {
            return None;
        }
        edge = (edge / 4 * 3).max(MIN_EDGE);
    }
}

fn encode(image: &DynamicImage, format: CopyFormat) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    match format {
        CopyFormat::Png => image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .ok()?,
        CopyFormat::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
                .encode_image(&image.to_rgb8())
                .ok()?;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, ImageReader, Rgb, RgbImage, Rgba, RgbaImage};

    use super::{CopyFormat, MAX_BYTES, MAX_EDGE, copy_within, make_copy, needs_copy};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 0])
        });
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn size(bytes: &[u8]) -> (u32, u32) {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_dimensions()
            .unwrap()
    }

    #[test]
    fn an_image_within_the_edge_and_the_bytes_is_sent_as_it_is() {
        assert!(!needs_copy("image/png", &png(MAX_EDGE, 40)));
        assert!(!needs_copy("image/svg+xml", &png(MAX_EDGE + 1, 40)));
        assert!(needs_copy("image/png", &png(MAX_EDGE + 1, 40)));
        assert!(needs_copy("image/png", &vec![0; MAX_BYTES as usize + 1]));
        assert!(!needs_copy("image/png", b"not an image"));
    }

    #[test]
    fn a_copy_fits_the_edge_keeps_the_shape_and_is_the_same_each_time() {
        let original = png(MAX_EDGE * 2, 100);
        let copy = make_copy(&original).unwrap();
        assert_eq!(copy.format, CopyFormat::Png);
        assert_eq!(size(&copy.bytes), (MAX_EDGE, 50));
        assert_eq!(make_copy(&original), Some(copy));
    }

    #[test]
    fn a_copy_too_large_as_a_png_is_a_jpeg_unless_it_has_transparent_pixels() {
        // Noise does not compress: as a PNG it is over the limit at the edge.
        // Over the 256 px a copy is not made smaller than.
        const EDGE: u32 = 400;
        const BYTES: u64 = 300 * 1024;
        let mut state = 1_u32;
        let mut noise = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as u8
        };
        let encode = |image: image::DynamicImage| {
            let mut bytes = Vec::new();
            image
                .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
                .unwrap();
            bytes
        };
        let opaque =
            encode(RgbImage::from_fn(EDGE, EDGE, |_, _| Rgb([noise(), noise(), noise()])).into());
        let copy = copy_within(&opaque, EDGE, BYTES).unwrap();
        assert_eq!(copy.format, CopyFormat::Jpeg);
        assert!(copy.bytes.len() as u64 <= BYTES);

        let clear = encode(
            RgbaImage::from_fn(EDGE, EDGE, |_, _| {
                Rgba([noise(), noise(), noise(), noise()])
            })
            .into(),
        );
        let copy = copy_within(&clear, EDGE, BYTES).unwrap();
        assert_eq!(copy.format, CopyFormat::Png);
        assert!(copy.bytes.len() as u64 <= BYTES);
        assert!(size(&copy.bytes).0 < EDGE);
    }

    #[test]
    fn an_image_that_does_not_decode_has_no_copy() {
        assert_eq!(make_copy(b"not an image"), None);
    }
}
