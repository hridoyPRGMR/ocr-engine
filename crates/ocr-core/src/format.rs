//! File type detection from magic bytes (never from file extensions).

use crate::error::{OcrError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    Jpeg,
    Png,
    WebP,
    Tiff,
    Pdf,
    Heic,
}

impl FileFormat {
    pub fn name(self) -> &'static str {
        match self {
            FileFormat::Jpeg => "jpeg",
            FileFormat::Png => "png",
            FileFormat::WebP => "webp",
            FileFormat::Tiff => "tiff",
            FileFormat::Pdf => "pdf",
            FileFormat::Heic => "heic",
        }
    }

    /// Formats that can be decoded as a single image (PDF is handled by the PDF path when
    /// libpdfium is loaded; HEIC is not supported).
    pub fn is_supported(self) -> bool {
        !matches!(self, FileFormat::Pdf | FileFormat::Heic)
    }
}

/// Image formats that are always supported. `pdf` is added at runtime when libpdfium is loaded
/// (see `Engine::supported_formats`).
pub const SUPPORTED_FORMATS: &[&str] = &["jpeg", "png", "webp", "tiff"];
/// Formats that are detected but rejected with `unsupported_format`. `pdf` is listed here at
/// runtime only when libpdfium is not available (see `Engine::detected_unsupported_formats`).
pub const DETECTED_UNSUPPORTED_FORMATS: &[&str] = &["heic"];

const HEIC_BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
];

/// Detect the format from the leading bytes. Returns `None` if unrecognized.
pub fn detect_format(data: &[u8]) -> Option<FileFormat> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(FileFormat::Jpeg);
    }
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(FileFormat::Png);
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(FileFormat::WebP);
    }
    if data.starts_with(&[b'I', b'I', 0x2A, 0x00]) || data.starts_with(&[b'M', b'M', 0x00, 0x2A]) {
        return Some(FileFormat::Tiff);
    }
    // PDF header may be preceded by a little junk; the spec allows it within the first 1024 bytes.
    let head = &data[..data.len().min(1024)];
    if head.windows(5).any(|w| w == b"%PDF-") {
        return Some(FileFormat::Pdf);
    }
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        let brand: &[u8] = &data[8..12];
        if HEIC_BRANDS.iter().any(|b| &b[..] == brand) {
            return Some(FileFormat::Heic);
        }
    }
    None
}

/// Detect the format and return a typed error if it is unknown or not yet supported.
pub fn require_supported(data: &[u8]) -> Result<FileFormat> {
    match detect_format(data) {
        Some(f) if f.is_supported() => Ok(f),
        Some(FileFormat::Pdf) => Err(OcrError::unsupported(
            "PDF input needs the PDF path (libpdfium); it is not available here",
        )),
        Some(FileFormat::Heic) => Err(OcrError::unsupported(
            "HEIC input is detected but not supported yet; convert to JPEG or PNG",
        )),
        Some(_) => unreachable!(),
        None => Err(OcrError::unsupported(
            "unrecognized file type; supported: jpeg, png, webp, tiff",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn detects_images() {
        assert_eq!(
            detect_format(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]),
            Some(FileFormat::Jpeg)
        );
        assert_eq!(
            detect_format(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
            Some(FileFormat::Png)
        );
        assert_eq!(
            detect_format(b"RIFF\x10\0\0\0WEBPVP8 "),
            Some(FileFormat::WebP)
        );
        assert_eq!(detect_format(b"II*\0\x08\0\0\0"), Some(FileFormat::Tiff));
        assert_eq!(detect_format(b"MM\0*\0\0\0\x08"), Some(FileFormat::Tiff));
    }

    #[test]
    fn detects_pdf_and_heic() {
        assert_eq!(detect_format(b"%PDF-1.7\n..."), Some(FileFormat::Pdf));
        assert_eq!(
            detect_format(b"\0\0\0\x18ftypheic\0\0\0\0"),
            Some(FileFormat::Heic)
        );
    }

    #[test]
    fn unknown_and_riff_non_webp() {
        assert_eq!(detect_format(b""), None);
        assert_eq!(detect_format(b"hello world, plain text"), None);
        assert_eq!(detect_format(b"RIFF\x10\0\0\0WAVEfmt "), None);
        assert_eq!(detect_format(b"\0\0\0\x18ftypavif\0\0\0\0"), None);
    }

    #[test]
    fn unsupported_errors_are_typed() {
        for data in [&b"%PDF-1.4"[..], b"\0\0\0\x18ftypheic\0\0\0\0", b"nope"] {
            let e = require_supported(data).unwrap_err();
            assert_eq!(e.code, ErrorCode::UnsupportedFormat);
        }
        assert!(require_supported(&[0xFF, 0xD8, 0xFF, 0]).is_ok());
    }
}
