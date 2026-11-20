//! Decode, EXIF orientation, decompression-bomb guard.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::error::{OcrError, Result};
use crate::format::{require_supported, FileFormat};

pub struct Decoded {
    pub image: DynamicImage,
    pub format: FileFormat,
    /// Clockwise rotation applied due to EXIF orientation (0/90/180/270).
    pub rotation_degrees: i32,
}

pub fn decode(data: &[u8], max_pixels: u64) -> Result<Decoded> {
    let format = require_supported(data)?;
    let fmt = match format {
        FileFormat::Jpeg => ImageFormat::Jpeg,
        FileFormat::Png => ImageFormat::Png,
        FileFormat::WebP => ImageFormat::WebP,
        FileFormat::Tiff => ImageFormat::Tiff,
        _ => unreachable!("require_supported filtered these"),
    };
    let reader = ImageReader::with_format(Cursor::new(data), fmt);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| OcrError::decode(format!("cannot read {} header: {e}", format.name())))?;

    // Guard against decompression bombs *before* allocating the pixel buffer.
    let (w, h) = decoder.dimensions();
    let pixels = w as u64 * h as u64;
    if pixels > max_pixels {
        return Err(OcrError::too_large(format!(
            "image is {w}x{h} ({pixels} px), limit is {max_pixels} px"
        )));
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some((max_pixels.saturating_mul(8)).max(64 << 20));
    decoder
        .set_limits(limits)
        .map_err(|e| OcrError::too_large(format!("image exceeds decode limits: {e}")))?;

    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| OcrError::decode(format!("cannot decode {}: {e}", format.name())))?;
    img.apply_orientation(orientation);

    use image::metadata::Orientation as O;
    let rotation_degrees = match orientation {
        O::NoTransforms | O::FlipHorizontal | O::FlipVertical => 0,
        O::Rotate90 | O::Rotate90FlipH => 90,
        O::Rotate180 => 180,
        O::Rotate270 | O::Rotate270FlipH => 270,
    };
    Ok(Decoded {
        image: img,
        format,
        rotation_degrees,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use image::{GrayImage, ImageEncoder};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = GrayImage::from_pixel(w, h, image::Luma([200]));
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::L8)
            .unwrap();
        out
    }

    #[test]
    fn decodes_png() {
        let d = decode(&png(20, 10), 1_000_000).unwrap();
        assert_eq!((d.image.width(), d.image.height()), (20, 10));
        assert_eq!(d.rotation_degrees, 0);
    }

    #[test]
    fn rejects_too_many_pixels() {
        let e = decode(&png(100, 100), 5_000).err().unwrap();
        assert_eq!(e.code, ErrorCode::TooLarge);
    }

    #[test]
    fn corrupt_is_decode_failed() {
        let mut d = png(50, 50);
        d.truncate(40);
        assert_eq!(
            decode(&d, 1_000_000).err().unwrap().code,
            ErrorCode::DecodeFailed
        );
    }
}
