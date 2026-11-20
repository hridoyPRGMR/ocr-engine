//! Text recognition via `ocrs` (on `rten`). Models are loaded once and reused.
//!
//! `ocrs` 0.14 exposes recognized characters and their boxes but **no confidence scores**, so every
//! `Word::confidence` produced here is `None`.

use std::path::Path;

use image::DynamicImage;
use ocrs::{ImageSource, OcrEngine, OcrEngineParams, TextItem};
use rten::Model;

use crate::document::BBox;
use crate::error::{OcrError, Result};
use crate::layout::Word;

pub struct Recognizer {
    engine: OcrEngine,
    pub model_version: String,
}

fn fnv1a(data: &[u8], mut h: u64) -> u64 {
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl Recognizer {
    pub fn load(detection: &Path, recognition: &Path) -> Result<Self> {
        let read = |p: &Path| {
            std::fs::read(p)
                .map_err(|e| OcrError::internal(format!("cannot read model {}: {e}", p.display())))
        };
        let det_bytes = read(detection)?;
        let rec_bytes = read(recognition)?;
        let h = fnv1a(&rec_bytes, fnv1a(&det_bytes, 0xcbf29ce484222325));
        let model_version = format!("ocrs-0.14+{:08x}", (h >> 32) as u32);
        let load = |b: Vec<u8>| {
            Model::load(b).map_err(|e| OcrError::internal(format!("cannot load model: {e}")))
        };
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: Some(load(det_bytes)?),
            recognition_model: Some(load(rec_bytes)?),
            ..Default::default()
        })
        .map_err(|e| OcrError::internal(format!("cannot create OCR engine: {e}")))?;
        Ok(Self {
            engine,
            model_version,
        })
    }

    /// Recognize words in `img`. Boxes are in `img` pixel coordinates.
    pub fn recognize(&self, img: &DynamicImage) -> Result<Vec<Word>> {
        let (w, h) = (img.width(), img.height());
        let rgb;
        let gray;
        let raw: &[u8] = match img {
            DynamicImage::ImageLuma8(g) => {
                gray = g;
                gray.as_raw()
            }
            _ => {
                rgb = img.to_rgb8();
                rgb.as_raw()
            }
        };
        let err =
            |e: &dyn std::fmt::Display| OcrError::internal(format!("recognition failed: {e}"));
        let src = ImageSource::from_bytes(raw, (w, h)).map_err(|e| err(&e))?;
        let input = self.engine.prepare_input(src).map_err(|e| err(&e))?;
        let word_rects = self.engine.detect_words(&input).map_err(|e| err(&e))?;
        let line_rects = self.engine.find_text_lines(&input, &word_rects);
        let lines = self
            .engine
            .recognize_text(&input, &line_rects)
            .map_err(|e| err(&e))?;

        let mut words = Vec::new();
        for line in lines.into_iter().flatten() {
            let hint = line_angle(&line);
            for word in line.words() {
                let text = word.to_string();
                if text.trim().is_empty() {
                    continue;
                }
                let r = word.bounding_rect();
                words.push(Word {
                    text,
                    bbox: BBox {
                        x: r.left(),
                        y: r.top(),
                        w: r.width(),
                        h: r.height(),
                    },
                    confidence: None,
                    angle_hint: hint,
                });
            }
        }
        Ok(words)
    }
}

/// Baseline angle of a recognised line (degrees, text running down to the right is positive) from
/// a least-squares fit of character centres, with the character count as weight. `None` for lines
/// too short to give a reliable slope.
fn line_angle(line: &ocrs::TextLine) -> Option<(f32, f32)> {
    let pts: Vec<(f32, f32)> = line
        .chars()
        .iter()
        .filter(|c| c.char != ' ')
        .map(|c| {
            (
                (c.rect.left() + c.rect.right()) as f32 / 2.0,
                (c.rect.top() + c.rect.bottom()) as f32 / 2.0,
            )
        })
        .collect();
    let n = pts.len() as f32;
    if pts.len() < 6 {
        return None;
    }
    let mean_h = line
        .chars()
        .iter()
        .map(|c| c.rect.height() as f32)
        .sum::<f32>()
        / line.chars().len() as f32;
    let (mx, my) = (
        pts.iter().map(|p| p.0).sum::<f32>() / n,
        pts.iter().map(|p| p.1).sum::<f32>() / n,
    );
    let sxx: f32 = pts.iter().map(|p| (p.0 - mx) * (p.0 - mx)).sum();
    let sxy: f32 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let span = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max)
        - pts.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    if sxx <= 0.0 || span < 3.0 * mean_h.max(1.0) {
        return None;
    }
    let ang = (sxy / sxx).atan().to_degrees();
    ang.is_finite().then_some((ang, n))
}
