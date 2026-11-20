//! Generic OCR engine core: image -> positioned text. No HTTP, no business logic.

pub mod config;
pub mod decode;
pub mod document;
pub mod engine;
pub mod error;
pub mod format;
pub mod layout;
pub mod preprocess;
pub mod recognize;

pub use document::{BBox, Column, Line, OcrDocument, Page, PageSource, Span, WordOut};
pub use engine::{
    Engine, EngineConfig, Granularity, Limits, OcrOptions, StageTimings, ENGINE_VERSION,
};
pub use error::{ErrorCode, OcrError, Result};
pub use format::{detect_format, FileFormat, DETECTED_UNSUPPORTED_FORMATS, SUPPORTED_FORMATS};
