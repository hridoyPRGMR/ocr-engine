//! The `Engine`: models + profiles + limits, and the end-to-end image pipeline.

use std::path::PathBuf;
use std::time::Instant;

use tracing::info;

use crate::config::Profiles;
use crate::decode::decode;
use crate::document::{OcrDocument, Page, PageSource};
use crate::error::{OcrError, Result};
use crate::layout::{average_confidence, reconstruct_lines, LayoutParams};
use crate::preprocess::preprocess;
use crate::recognize::Recognizer;

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct Limits {
    /// Maximum decoded pixels per image (decompression-bomb guard). Default 40 MP.
    pub max_pixels: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 40_000_000,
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
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            profile: "document".into(),
            granularity: Granularity::Lines,
            include_plain_text: false,
            min_confidence: 0.80,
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
}

pub struct Engine {
    recognizer: Recognizer,
    profiles: Profiles,
    limits: Limits,
}

impl Engine {
    pub fn new(cfg: EngineConfig) -> Result<Self> {
        let profiles = match &cfg.profiles_path {
            Some(p) => Profiles::from_path(p)?,
            None => Profiles::embedded(),
        };
        let recognizer = Recognizer::load(&cfg.detection_model, &cfg.recognition_model)?;
        Ok(Self {
            recognizer,
            profiles,
            limits: cfg.limits,
        })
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
        let start = Instant::now();
        let mut t = StageTimings::default();

        let s = Instant::now();
        let decoded = decode(data, self.limits.max_pixels)?;
        let (width, height) = (decoded.image.width(), decoded.image.height());
        t.decode_ms = s.elapsed().as_millis() as u64;

        let s = Instant::now();
        let pre = preprocess(decoded.image, profile);
        t.preprocess_ms = s.elapsed().as_millis() as u64;

        let s = Instant::now();
        let mut words = self.recognizer.recognize(&pre.image)?;
        t.recognize_ms = s.elapsed().as_millis() as u64;

        let s = Instant::now();
        // Map boxes back to the (EXIF-oriented) original pixel space.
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
        let lines = reconstruct_lines(
            words,
            &LayoutParams {
                column_gap: profile.column_gap,
                min_confidence: opts.min_confidence,
                include_words: opts.granularity == Granularity::Words,
                ..Default::default()
            },
            0,
        );
        let plain_text = opts.include_plain_text.then(|| {
            lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        t.layout_ms = s.elapsed().as_millis() as u64;

        let duration_ms = start.elapsed().as_millis() as u64;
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
            deskew_degrees = pre.deskew_degrees,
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
                    lines,
                }],
                plain_text,
            },
            t,
        ))
    }
}
