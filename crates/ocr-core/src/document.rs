//! The `OcrDocument` output contract (`/v1`). camelCase JSON; only additive changes within `/v1`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl BBox {
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn union(&self, o: &BBox) -> BBox {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        BBox {
            x,
            y,
            w: self.right().max(o.right()) - x,
            h: self.bottom().max(o.bottom()) - y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageSource {
    Image,
    /// PDF page read from its text layer.
    PdfText,
    /// PDF page rasterized and recognized.
    PdfOcr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrDocument {
    pub engine_version: String,
    pub model_version: String,
    pub duration_ms: u64,
    pub pages: Vec<Page>,
    pub plain_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    /// 0-based page number within the source document (always 0 for images). With a `pages`
    /// selection this is the original page number, not the position in the `pages` array.
    pub index: usize,
    /// Pixels. For PDF pages: PDF points x `dpi`/72 (see `dpi`).
    pub width: u32,
    pub height: u32,
    pub source: PageSource,
    /// Clockwise rotation applied from EXIF orientation (0, 90, 180, 270).
    pub rotation_degrees: i32,
    /// Mean word confidence; `null` when the recognizer provides no confidence.
    pub average_confidence: Option<f32>,
    /// PDF pages only (`null` for images): the DPI at which `width`, `height` and all boxes on
    /// this page are expressed (1 px = 72/dpi PDF points). Normally the configured render DPI;
    /// lower when the page would otherwise exceed the pixel limit.
    pub dpi: Option<f32>,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    /// Unique across the whole document.
    pub index: usize,
    pub text: String,
    pub bbox: BBox,
    pub columns: Vec<Column>,
    /// Minimum word confidence in the line; `null` when unavailable.
    pub min_confidence: Option<f32>,
    pub low_confidence_spans: Vec<Span>,
    /// Only filled for `granularity=words`.
    pub words: Option<Vec<WordOut>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub text: String,
    pub bbox: BBox,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Span {
    pub text: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordOut {
    pub text: String,
    pub bbox: BBox,
    pub confidence: Option<f32>,
}
