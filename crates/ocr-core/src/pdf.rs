//! PDF support (Phase 2) on top of `pdfium-render` (pdfium is BSD-3/Apache-2.0; no AGPL code).
//!
//! * `libpdfium` is loaded dynamically at startup. If it is missing the engine still serves images
//!   and reports PDF as unavailable.
//! * pdfium is not thread-safe. Two layers protect it: the crate's `thread_safe` feature (a mutex
//!   around every FFI call) and a process-wide [`PDFIUM_LOCK`] that this module holds for every
//!   multi-call sequence (open, extract a page, render a page, close). The lock is **never** held
//!   while OCR runs, so slow inference on one request does not block pdfium work of another.
//!   All of this runs on blocking threads (`spawn_blocking` in the server), never on the async runtime.
//! * Coordinates: every page is expressed in pixels at an effective DPI (`dpi` on the page): PDF
//!   points x dpi/72, origin top-left (Y axis flipped), page rotation applied. This is the same
//!   unit for the text-layer path and the scanned (rasterized) path.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use image::DynamicImage;
use pdfium_render::prelude::*;
use tracing::{info, warn};

use crate::document::{BBox, PageSource};
use crate::error::{ErrorCode, OcrError, Result};
use crate::layout::Word;

/// A page whose text layer has fewer non-whitespace characters than this is treated as scanned
/// in `auto` mode.
pub const MIN_TEXT_CHARS: usize = 20;
pub const DEFAULT_RENDER_DPI: f32 = 200.0;
pub const DEFAULT_MAX_PAGES: usize = 20;
/// DPI of the pdfium coordinate unit: 1 PDF point = 1/72 inch.
const POINTS_PER_INCH: f32 = 72.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfMode {
    /// Per page: text layer when it has enough text, otherwise rasterize and OCR.
    #[default]
    Auto,
    /// Text layer only; pages without text come back with no lines.
    TextOnly,
    /// Always rasterize and OCR.
    OcrOnly,
}

impl PdfMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "auto" => Ok(Self::Auto),
            "text-only" => Ok(Self::TextOnly),
            "ocr-only" => Ok(Self::OcrOnly),
            _ => Err(OcrError::invalid(
                "pdfMode must be `auto`, `text-only` or `ocr-only`",
            )),
        }
    }
}

/// Which path a page takes, given the mode and the number of non-whitespace text-layer characters.
pub fn decide_source(mode: PdfMode, text_chars: usize) -> PageSource {
    match mode {
        PdfMode::TextOnly => PageSource::PdfText,
        PdfMode::OcrOnly => PageSource::PdfOcr,
        PdfMode::Auto if text_chars >= MIN_TEXT_CHARS => PageSource::PdfText,
        PdfMode::Auto => PageSource::PdfOcr,
    }
}

/// A set of 1-based page ranges, e.g. `1-3`, `2`, `1,3-4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSelection(Vec<(usize, usize)>);

impl PageSelection {
    pub fn parse(s: &str) -> Result<Self> {
        let bad = |why: &str| {
            OcrError::invalid(format!(
                "invalid pages `{s}`: {why} (expected e.g. `2`, `1-3` or `1,3-4`; 1-based)"
            ))
        };
        let mut ranges = Vec::new();
        for part in s.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(bad("empty element"));
            }
            let num = |t: &str| -> Result<usize> {
                let t = t.trim();
                if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) || t.len() > 6 {
                    return Err(bad("not a page number"));
                }
                let n: usize = t.parse().map_err(|_| bad("not a page number"))?;
                if n == 0 {
                    return Err(bad("pages start at 1"));
                }
                Ok(n)
            };
            let (a, b) = match part.split_once('-') {
                Some((a, b)) => (num(a)?, num(b)?),
                None => {
                    let n = num(part)?;
                    (n, n)
                }
            };
            if a > b {
                return Err(bad("range start is after its end"));
            }
            ranges.push((a, b));
        }
        Ok(Self(ranges))
    }

    /// Resolve against the document's page count into sorted, unique, 0-based indexes.
    /// Pages beyond the end of the document are an `invalid_request`.
    pub fn resolve(&self, total: usize) -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for &(a, b) in &self.0 {
            if b > total {
                return Err(OcrError::invalid(format!(
                    "pages requests page {b} but the document has {total} page(s)"
                )));
            }
            out.extend((a - 1)..b);
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }
}

/// DPI to use for a page so that its pixel count stays within `max_pixels`.
pub fn effective_dpi(width_pt: f32, height_pt: f32, dpi: f32, max_pixels: u64) -> f32 {
    let scale = dpi / POINTS_PER_INCH;
    let pixels = (width_pt * scale) as f64 * (height_pt * scale) as f64;
    if pixels > max_pixels as f64 && pixels > 0.0 {
        dpi * ((max_pixels as f64 / pixels).sqrt() as f32)
    } else {
        dpi
    }
}

#[derive(Debug, Clone, Default)]
pub struct PdfConfig {
    /// File or directory containing libpdfium. `None`: try `vendor/pdfium`, then the system loader.
    pub pdfium_path: Option<PathBuf>,
    /// Rasterization DPI for scanned pages (and the unit of PDF coordinates). 0 = default (200).
    pub render_dpi: f32,
}

impl PdfConfig {
    pub fn render_dpi(&self) -> f32 {
        if self.render_dpi > 0.0 {
            self.render_dpi
        } else {
            DEFAULT_RENDER_DPI
        }
    }
}

static PDFIUM: OnceLock<std::result::Result<Pdfium, String>> = OnceLock::new();
static PDFIUM_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    PDFIUM_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn candidates(cfg: &PdfConfig) -> Vec<PathBuf> {
    let from_dir = |d: &Path| {
        vec![
            Pdfium::pdfium_platform_library_name_at_path(d),
            Pdfium::pdfium_platform_library_name_at_path(&d.join("lib")),
        ]
    };
    match &cfg.pdfium_path {
        Some(p) if p.is_dir() => from_dir(p),
        Some(p) => vec![p.clone()],
        None => {
            let mut c = from_dir(Path::new("vendor/pdfium"));
            c.push(PathBuf::from(Pdfium::pdfium_platform_library_name())); // system loader
            c
        }
    }
}

fn load_library(cfg: &PdfConfig) -> std::result::Result<Pdfium, String> {
    let mut last = String::from("no candidate paths");
    for c in candidates(cfg) {
        match Pdfium::bind_to_library(&c) {
            Ok(b) => {
                info!(path = %c.display(), "pdfium loaded");
                return Ok(Pdfium::new(b));
            }
            Err(e) => last = format!("{}: {e}", c.display()),
        }
    }
    Err(last)
}

/// A loaded pdfium. pdfium is process-global, so the first successful or failed load wins.
pub struct PdfBackend {
    pdfium: &'static Pdfium,
    pub render_dpi: f32,
}

impl PdfBackend {
    /// `None` (with a warning) when libpdfium cannot be loaded.
    pub fn load(cfg: &PdfConfig) -> Option<Self> {
        let _g = lock();
        match PDFIUM.get_or_init(|| load_library(cfg)) {
            Ok(p) => Some(Self {
                pdfium: p,
                render_dpi: cfg.render_dpi(),
            }),
            Err(e) => {
                warn!(error = %e, "libpdfium not available: PDF support disabled (run scripts/download-pdfium.sh or set OCR_PDFIUM_PATH)");
                None
            }
        }
    }

    pub fn open<'a>(&self, data: &'a [u8]) -> Result<PdfSession<'a>> {
        let _g = lock();
        match self.pdfium.load_pdf_from_byte_slice(data, None) {
            Ok(doc) => {
                let pages = doc.pages().len() as usize;
                if pages == 0 {
                    return Err(OcrError::new(ErrorCode::PdfCorrupt, "PDF has no pages"));
                }
                Ok(PdfSession {
                    doc: Some(doc),
                    pages,
                })
            }
            Err(e) => Err(map_load_error(e)),
        }
    }
}

fn map_load_error(e: PdfiumError) -> OcrError {
    match e {
        PdfiumError::PdfiumLibraryInternalError(
            PdfiumInternalError::PasswordError | PdfiumInternalError::SecurityError,
        ) => OcrError::new(
            ErrorCode::PdfEncrypted,
            "PDF is encrypted or password-protected; remove the password and retry",
        ),
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => OcrError::new(
            ErrorCode::PdfCorrupt,
            "PDF is corrupt or truncated (cannot parse its structure)",
        ),
        PdfiumError::PdfiumLibraryInternalError(_) => {
            OcrError::new(ErrorCode::PdfCorrupt, "PDF could not be opened")
        }
        other => OcrError::new(
            ErrorCode::PdfCorrupt,
            format!("PDF is corrupt or unreadable ({other})"),
        ),
    }
}

/// Words of one page in pixel coordinates (top-left origin) at `dpi`.
pub struct PageText {
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    pub words: Vec<Word>,
    /// Non-whitespace characters in the text layer.
    pub text_chars: usize,
}

pub struct PdfSession<'a> {
    doc: Option<PdfDocument<'a>>,
    pages: usize,
}

impl Drop for PdfSession<'_> {
    fn drop(&mut self) {
        // Close the document under the pdfium lock.
        let _g = lock();
        self.doc = None;
    }
}

fn page_err(index: usize, e: impl std::fmt::Display) -> OcrError {
    OcrError::new(
        ErrorCode::PdfCorrupt,
        format!("cannot read PDF page {}: {e}", index + 1),
    )
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || c.is_control() || c == '\u{fffe}' || c == '\u{ffff}' || c == '\u{feff}'
}

fn push_char(out: &mut String, c: char) {
    match c {
        '\u{fb00}' => out.push_str("ff"),
        '\u{fb01}' => out.push_str("fi"),
        '\u{fb02}' => out.push_str("fl"),
        '\u{fb03}' => out.push_str("ffi"),
        '\u{fb04}' => out.push_str("ffl"),
        _ => out.push(c),
    }
}

/// Accumulates characters (with pixel boxes) into words. Pure; unit-tested without pdfium.
#[derive(Default)]
pub struct WordBuilder {
    words: Vec<Word>,
    text: String,
    bbox: Option<BBox>,
}

impl WordBuilder {
    pub fn flush(&mut self) {
        if let Some(b) = self.bbox.take() {
            if !self.text.is_empty() && b.w > 0 && b.h > 0 {
                self.words.push(Word {
                    text: std::mem::take(&mut self.text),
                    bbox: b,
                    confidence: Some(1.0),
                    angle_hint: None,
                });
            }
        }
        self.text.clear();
    }

    /// Add a visible character with its pixel box.
    pub fn push(&mut self, c: char, b: BBox) {
        if let Some(cur) = &self.bbox {
            let h = cur.h.max(b.h) as f32;
            let gap = (b.x - cur.right()) as f32;
            let dy = ((b.y as f32 + b.h as f32 / 2.0) - (cur.y as f32 + cur.h as f32 / 2.0)).abs();
            // New word on: a gap wider than a thin space (for PDFs that position glyphs without
            // space characters), a jump backwards (new line), or a vertical shift.
            if gap > 0.2 * h || gap < -0.6 * h || dy > 0.5 * cur.h as f32 {
                self.flush();
            }
        }
        push_char(&mut self.text, c);
        self.bbox = Some(match &self.bbox {
            Some(cur) => cur.union(&b),
            None => b,
        });
    }

    pub fn separator(&mut self) {
        self.flush();
    }

    pub fn finish(mut self) -> Vec<Word> {
        self.flush();
        self.words
    }
}

impl<'a> PdfSession<'a> {
    pub fn page_count(&self) -> usize {
        self.pages
    }

    fn doc(&self) -> &PdfDocument<'a> {
        self.doc.as_ref().expect("session is open")
    }

    /// Page size in pixels and the effective DPI (shrunk if the page would exceed `max_pixels`).
    fn geometry(page: &PdfPage<'_>, dpi: f32, max_pixels: u64) -> Result<(u32, u32, f32)> {
        let (w_pt, h_pt) = (page.width().value, page.height().value);
        if !(w_pt.is_finite() && h_pt.is_finite()) || w_pt <= 0.0 || h_pt <= 0.0 {
            return Err(OcrError::new(ErrorCode::PdfCorrupt, "PDF page has no size"));
        }
        let eff = effective_dpi(w_pt, h_pt, dpi, max_pixels);
        let k = eff / POINTS_PER_INCH;
        // Floor (with an epsilon for exact fits) so the area never exceeds `max_pixels`.
        let (w, h) = (
            ((w_pt * k + 1e-3).floor() as u32).max(1),
            ((h_pt * k + 1e-3).floor() as u32).max(1),
        );
        if w as u64 * h as u64 > max_pixels.saturating_mul(2) {
            return Err(OcrError::too_large("PDF page is too large to rasterize"));
        }
        Ok((w, h, eff))
    }

    /// Extract the text layer of page `index` (0-based) as word boxes.
    pub fn extract_text(&self, index: usize, dpi: f32, max_pixels: u64) -> Result<PageText> {
        let _g = lock();
        let page = self
            .doc()
            .pages()
            .get(index as i32)
            .map_err(|e| page_err(index, e))?;
        let (width, height, eff) = Self::geometry(&page, dpi, max_pixels)?;
        let text = page.text().map_err(|e| page_err(index, e))?;
        let cfg = PdfRenderConfig::new().set_target_size(width as i32, height as i32);
        let to_px = |x: PdfPoints, y: PdfPoints| page.points_to_pixels(x, y, &cfg).ok();

        let mut wb = WordBuilder::default();
        let mut text_chars = 0usize;
        for ch in text.chars().iter() {
            let Some(c) = ch.unicode_char() else {
                wb.separator();
                continue;
            };
            if is_separator(c) {
                wb.separator();
                continue;
            }
            text_chars += 1;
            let rect = match ch.loose_bounds().or_else(|_| ch.tight_bounds()) {
                Ok(r) => r,
                Err(_) => {
                    wb.separator();
                    continue;
                }
            };
            // Convert two opposite corners; the device transform handles Y flip, crop box and
            // page rotation, so take min/max afterwards.
            let (Some(a), Some(b)) = (
                to_px(rect.left(), rect.top()),
                to_px(rect.right(), rect.bottom()),
            ) else {
                wb.separator();
                continue;
            };
            let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
            let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
            if x1 <= x0 || y1 <= y0 {
                wb.separator(); // zero-size glyph (e.g. invisible); contributes no box
                continue;
            }
            wb.push(
                c,
                BBox {
                    x: x0,
                    y: y0,
                    w: x1 - x0,
                    h: y1 - y0,
                },
            );
        }
        Ok(PageText {
            width,
            height,
            dpi: eff,
            words: wb.finish(),
            text_chars,
        })
    }

    /// Rasterize page `index` (0-based). Returns the image and the effective DPI.
    pub fn render(&self, index: usize, dpi: f32, max_pixels: u64) -> Result<(DynamicImage, f32)> {
        let _g = lock();
        let page = self
            .doc()
            .pages()
            .get(index as i32)
            .map_err(|e| page_err(index, e))?;
        let (width, height, eff) = Self::geometry(&page, dpi, max_pixels)?;
        let cfg = PdfRenderConfig::new().set_target_size(width as i32, height as i32);
        let bitmap = page.render_with_config(&cfg).map_err(|e| {
            OcrError::internal(format!("cannot render PDF page {}: {e}", index + 1))
        })?;
        let img = bitmap
            .as_image()
            .map_err(|e| OcrError::internal(format!("cannot read rendered page: {e}")))?;
        // Drop alpha; page backgrounds are opaque white.
        Ok((DynamicImage::ImageRgb8(img.to_rgb8()), eff))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(s: &str, total: usize) -> Result<Vec<usize>> {
        PageSelection::parse(s)?.resolve(total)
    }

    #[test]
    fn page_ranges() {
        assert_eq!(sel("2", 5).unwrap(), vec![1]);
        assert_eq!(sel("1-3", 5).unwrap(), vec![0, 1, 2]);
        assert_eq!(sel("1,3-4", 5).unwrap(), vec![0, 2, 3]);
        assert_eq!(sel(" 4 , 1-2 ,2", 5).unwrap(), vec![0, 1, 3]); // sorted, deduped
        assert_eq!(sel("5-5", 5).unwrap(), vec![4]);
    }

    #[test]
    fn page_range_errors() {
        for bad in [
            "", "0", "0-2", "a", "1-", "-2", "3-1", "1,,2", "1-2-3", "1.5", "+1", "1,", " ",
        ] {
            let e = PageSelection::parse(bad).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidRequest, "{bad:?}");
        }
        let e = sel("6", 5).unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidRequest);
        assert!(sel("1-6", 5).is_err());
    }

    #[test]
    fn auto_mode_threshold() {
        use PageSource::*;
        assert_eq!(decide_source(PdfMode::Auto, 0), PdfOcr);
        assert_eq!(decide_source(PdfMode::Auto, MIN_TEXT_CHARS - 1), PdfOcr);
        assert_eq!(decide_source(PdfMode::Auto, MIN_TEXT_CHARS), PdfText);
        assert_eq!(decide_source(PdfMode::Auto, 5000), PdfText);
        assert_eq!(decide_source(PdfMode::TextOnly, 0), PdfText);
        assert_eq!(decide_source(PdfMode::OcrOnly, 5000), PdfOcr);
    }

    #[test]
    fn pdf_mode_parsing() {
        assert_eq!(PdfMode::parse("auto").unwrap(), PdfMode::Auto);
        assert_eq!(PdfMode::parse("text-only").unwrap(), PdfMode::TextOnly);
        assert_eq!(PdfMode::parse("ocr-only").unwrap(), PdfMode::OcrOnly);
        assert_eq!(
            PdfMode::parse("AUTO").unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn dpi_is_reduced_to_fit_pixel_limit() {
        // Letter at 200 DPI = 1700x2200 = 3.74 MP.
        assert_eq!(effective_dpi(612.0, 792.0, 200.0, 40_000_000), 200.0);
        let d = effective_dpi(612.0, 792.0, 300.0, 1_000_000);
        assert!(d < 300.0 && d > 100.0);
        let k = d / 72.0;
        assert!((612.0 * k) * (792.0 * k) <= 1_000_001.0);
    }

    fn b(x: i32, y: i32, w: i32, h: i32) -> BBox {
        BBox { x, y, w, h }
    }

    #[test]
    fn words_split_on_separators_gaps_and_lines() {
        let mut wb = WordBuilder::default();
        // "ab" then a wide gap then "c" (no space char), then a new line "d".
        wb.push('a', b(0, 0, 10, 12));
        wb.push('b', b(10, 0, 10, 12));
        wb.push('c', b(30, 0, 10, 12)); // gap 10 > 0.2*12
        wb.separator();
        wb.push('d', b(0, 20, 10, 12)); // vertical shift
        wb.push('\u{fb01}', b(10, 20, 10, 12)); // ligature expands
        let words = wb.finish();
        let t: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(t, ["ab", "c", "dfi"]);
        assert_eq!(words[0].bbox, b(0, 0, 20, 12));
        assert_eq!(words[0].confidence, Some(1.0));
    }
}
