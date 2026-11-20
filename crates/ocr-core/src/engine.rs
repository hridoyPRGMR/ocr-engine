//! The `Engine`: models + profiles + limits, and the end-to-end image pipeline.

use std::path::PathBuf;
use std::time::Instant;

use tracing::info;

use image::DynamicImage;

use crate::config::{Profile, Profiles};
use crate::decode::decode;
use crate::document::{Line, OcrDocument, Page, PageSource};
use crate::error::{OcrError, Result};
use crate::format::{detect_format, FileFormat, DETECTED_UNSUPPORTED_FORMATS, SUPPORTED_FORMATS};
use crate::layout::{average_confidence, reconstruct_lines, LayoutParams};
use crate::pdf::{
    decide_source, PageSelection, PdfBackend, PdfConfig, PdfMode, PdfSession, DEFAULT_MAX_PAGES,
};
use crate::preprocess::preprocess;
use crate::recognize::Recognizer;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Limits {
    /// Maximum decoded pixels per image (decompression-bomb guard). Default 40 MP.
    pub max_pixels: u64,
    /// Maximum pages processed per PDF (after applying `pages`). Default 20.
    pub max_pages: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 40_000_000,
            max_pages: DEFAULT_MAX_PAGES,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub detection_model: PathBuf,
    pub recognition_model: PathBuf,
    /// Optional profiles TOML overriding the embedded defaults.
    pub profiles_path: Option<PathBuf>,
    pub limits: Limits,
    /// PDF support (libpdfium location, render DPI). Missing libpdfium disables PDF only.
    pub pdf: PdfConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Granularity {
    #[default]
    Lines,
    Words,
}

#[derive(Debug, Clone)]
pub struct OcrOptions {
    pub profile: String,
    pub granularity: Granularity,
    pub include_plain_text: bool,
    pub min_confidence: f32,
    /// PDF only: how each page is read.
    pub pdf_mode: PdfMode,
    /// PDF only: 1-based page selection; `None` = all pages. Ignored for images.
    pub pages: Option<PageSelection>,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            profile: "document".into(),
            granularity: Granularity::Lines,
            include_plain_text: false,
            min_confidence: 0.80,
            pdf_mode: PdfMode::Auto,
            pages: None,
        }
    }
}

/// Per-stage timings in milliseconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct StageTimings {
    pub decode_ms: u64,
    pub preprocess_ms: u64,
    pub recognize_ms: u64,
    pub layout_ms: u64,
    /// PDF only: time in pdfium (open, text extraction, rasterization), summed over pages.
    pub pdf_ms: u64,
    /// Pages in the result.
    pub pages: usize,
}

pub struct Engine {
    recognizer: Recognizer,
    profiles: Profiles,
    limits: Limits,
    pdf: Option<PdfBackend>,
}

impl Engine {
    pub fn new(cfg: EngineConfig) -> Result<Self> {
        let profiles = match &cfg.profiles_path {
            Some(p) => Profiles::from_path(p)?,
            None => Profiles::embedded(),
        };
        let recognizer = Recognizer::load(&cfg.detection_model, &cfg.recognition_model)?;
        let pdf = PdfBackend::load(&cfg.pdf);
        Ok(Self {
            recognizer,
            profiles,
            limits: cfg.limits,
            pdf,
        })
    }

    /// Whether libpdfium was loaded (PDF input accepted).
    pub fn pdf_supported(&self) -> bool {
        self.pdf.is_some()
    }
    pub fn pdf_render_dpi(&self) -> Option<f32> {
        self.pdf.as_ref().map(|p| p.render_dpi)
    }
    /// Formats accepted right now (images, plus `pdf` when libpdfium is loaded).
    pub fn supported_formats(&self) -> Vec<&'static str> {
        let mut v = SUPPORTED_FORMATS.to_vec();
        if self.pdf.is_some() {
            v.push("pdf");
        }
        v
    }
    /// Formats detected but rejected (`heic`, and `pdf` when libpdfium is missing).
    pub fn detected_unsupported_formats(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.pdf.is_none() {
            v.push("pdf");
        }
        v.extend_from_slice(DETECTED_UNSUPPORTED_FORMATS);
        v
    }

    pub fn model_version(&self) -> &str {
        &self.recognizer.model_version
    }
    pub fn profile_names(&self) -> Vec<String> {
        self.profiles.names()
    }
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Run the full pipeline on an encoded image. CPU-bound: call from a blocking thread.
    pub fn process(&self, data: &[u8], opts: &OcrOptions) -> Result<OcrDocument> {
        self.process_timed(data, opts).map(|(d, _)| d)
    }

    pub fn process_timed(
        &self,
        data: &[u8],
        opts: &OcrOptions,
    ) -> Result<(OcrDocument, StageTimings)> {
        if !(0.0..=1.0).contains(&opts.min_confidence) {
            return Err(OcrError::invalid("minConfidence must be between 0 and 1"));
        }
        let profile = self.profiles.get(&opts.profile)?;
        if detect_format(data) == Some(FileFormat::Pdf) {
            return match &self.pdf {
                Some(backend) => self.process_pdf(backend, data, opts, profile),
                None => Err(OcrError::unsupported(
                    "PDF support is unavailable: libpdfium is not loaded (see OCR_PDFIUM_PATH / scripts/download-pdfium.sh)",
                )),
            };
        }
        let start = Instant::now();
        let mut t = StageTimings::default();

        let s = Instant::now();
        let decoded = decode(data, self.limits.max_pixels)?;
        let (width, height) = (decoded.image.width(), decoded.image.height());
        t.decode_ms = s.elapsed().as_millis() as u64;

        let (lines, avg) = self.ocr_image(decoded.image, profile, opts, 0, &mut t)?;
        let plain_text = opts.include_plain_text.then(|| join_lines(&lines));

        let duration_ms = start.elapsed().as_millis() as u64;
        t.pages = 1;
        info!(
            decode_ms = t.decode_ms,
            preprocess_ms = t.preprocess_ms,
            recognize_ms = t.recognize_ms,
            layout_ms = t.layout_ms,
            total_ms = duration_ms,
            width,
            height,
            lines = lines.len(),
            profile = %opts.profile,
            "ocr stages"
        );

        Ok((
            OcrDocument {
                engine_version: ENGINE_VERSION.into(),
                model_version: self.recognizer.model_version.clone(),
                duration_ms,
                pages: vec![Page {
                    index: 0,
                    width,
                    height,
                    source: PageSource::Image,
                    rotation_degrees: decoded.rotation_degrees,
                    average_confidence: avg,
                    dpi: None,
                    lines,
                }],
                plain_text,
            },
            t,
        ))
    }

    /// The shared image pipeline: preprocess -> ocrs -> map boxes back -> layout.
    /// Boxes are in the coordinate space of `image` (before preprocessing downscale).
    fn ocr_image(
        &self,
        image: DynamicImage,
        profile: &Profile,
        opts: &OcrOptions,
        first_index: usize,
        t: &mut StageTimings,
    ) -> Result<(Vec<Line>, Option<f32>)> {
        let s = Instant::now();
        let pre = preprocess(image, profile);
        t.preprocess_ms += s.elapsed().as_millis() as u64;

        let s = Instant::now();
        let mut words = self.recognizer.recognize(&pre.image)?;
        t.recognize_ms += s.elapsed().as_millis() as u64;

        let s = Instant::now();
        // Map boxes back to the original pixel space.
        if (pre.scale - 1.0).abs() > f32::EPSILON {
            let inv = 1.0 / pre.scale;
            for w in &mut words {
                let b = &mut w.bbox;
                let (r, btm) = (
                    (b.right() as f32 * inv).round(),
                    (b.bottom() as f32 * inv).round(),
                );
                b.x = (b.x as f32 * inv).round() as i32;
                b.y = (b.y as f32 * inv).round() as i32;
                b.w = r as i32 - b.x;
                b.h = btm as i32 - b.y;
            }
        }
        let avg = average_confidence(&words);
        let lines = self.layout(words, profile, opts, first_index);
        t.layout_ms += s.elapsed().as_millis() as u64;
        Ok((lines, avg))
    }

    fn layout(
        &self,
        words: Vec<crate::layout::Word>,
        profile: &Profile,
        opts: &OcrOptions,
        first_index: usize,
    ) -> Vec<Line> {
        reconstruct_lines(
            words,
            &LayoutParams {
                column_gap: profile.column_gap,
                min_confidence: opts.min_confidence,
                include_words: opts.granularity == Granularity::Words,
                slope_aware: profile.slope_aware,
                line_tolerance: profile.line_tolerance,
            },
            first_index,
        )
    }

    fn process_pdf(
        &self,
        backend: &PdfBackend,
        data: &[u8],
        opts: &OcrOptions,
        profile: &Profile,
    ) -> Result<(OcrDocument, StageTimings)> {
        let start = Instant::now();
        let mut t = StageTimings::default();
        let timed = |t: &mut u64, s: Instant| *t += s.elapsed().as_millis() as u64;

        let s = Instant::now();
        let session: PdfSession<'_> = backend.open(data)?;
        timed(&mut t.pdf_ms, s);

        let total = session.page_count();
        let selected: Vec<usize> = match &opts.pages {
            Some(sel) => sel.resolve(total)?,
            None => (0..total).collect(),
        };
        if selected.len() > self.limits.max_pages {
            return Err(OcrError::too_large(format!(
                "PDF selects {} pages, limit is {} (use the `pages` option, e.g. pages=1-{})",
                selected.len(),
                self.limits.max_pages,
                self.limits.max_pages
            )));
        }

        let dpi = backend.render_dpi;
        let max_px = self.limits.max_pixels;
        let mut pages = Vec::with_capacity(selected.len());
        let mut next_line = 0usize;
        for &idx in &selected {
            let page_start = Instant::now();
            // Text layer first (cheap), unless ocr-only.
            let text = if opts.pdf_mode == PdfMode::OcrOnly {
                None
            } else {
                let s = Instant::now();
                let r = session.extract_text(idx, dpi, max_px)?;
                timed(&mut t.pdf_ms, s);
                Some(r)
            };
            let chars = text.as_ref().map_or(0, |p| p.text_chars);
            let source = decide_source(opts.pdf_mode, chars);

            let (width, height, eff_dpi, lines, avg) = match (source, text) {
                (PageSource::PdfText, Some(p)) => {
                    let s = Instant::now();
                    let avg = average_confidence(&p.words);
                    let lines = self.layout(p.words, profile, opts, next_line);
                    t.layout_ms += s.elapsed().as_millis() as u64;
                    (p.width, p.height, p.dpi, lines, avg)
                }
                _ => {
                    let s = Instant::now();
                    let (img, eff) = session.render(idx, dpi, max_px)?;
                    timed(&mut t.pdf_ms, s);
                    let (w, h) = (img.width(), img.height());
                    let (lines, avg) = self.ocr_image(img, profile, opts, next_line, &mut t)?;
                    (w, h, eff, lines, avg)
                }
            };
            info!(
                page = idx + 1,
                source = ?source,
                text_chars = chars,
                lines = lines.len(),
                dpi = eff_dpi,
                page_ms = page_start.elapsed().as_millis() as u64,
                "pdf page"
            );
            next_line += lines.len();
            pages.push(Page {
                index: idx,
                width,
                height,
                source,
                rotation_degrees: 0,
                average_confidence: avg,
                dpi: Some(eff_dpi),
                lines,
            });
        }
        drop(session);

        let plain_text = opts.include_plain_text.then(|| {
            pages
                .iter()
                .filter(|p| !p.lines.is_empty())
                .map(|p| join_lines(&p.lines))
                .collect::<Vec<_>>()
                .join("\n\n")
        });
        t.pages = pages.len();
        let duration_ms = start.elapsed().as_millis() as u64;
        info!(
            pdf_ms = t.pdf_ms,
            preprocess_ms = t.preprocess_ms,
            recognize_ms = t.recognize_ms,
            layout_ms = t.layout_ms,
            total_ms = duration_ms,
            pages = pages.len(),
            total_pages = total,
            mode = ?opts.pdf_mode,
            "pdf stages"
        );
        Ok((
            OcrDocument {
                engine_version: ENGINE_VERSION.into(),
                model_version: self.recognizer.model_version.clone(),
                duration_ms,
                pages,
                plain_text,
            },
            t,
        ))
    }
}

fn join_lines(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
