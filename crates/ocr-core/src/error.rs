//! Typed errors with stable, machine-readable codes.

use serde::Serialize;

/// Stable error codes. Within `/v1` these strings never change; new codes may be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedFormat,
    TooLarge,
    DecodeFailed,
    /// Password-protected / encrypted PDF.
    PdfEncrypted,
    /// PDF that cannot be parsed or has unreadable pages.
    PdfCorrupt,
    /// Unknown profile, bad option value, ...
    InvalidRequest,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::UnsupportedFormat => "unsupported_format",
            ErrorCode::TooLarge => "too_large",
            ErrorCode::DecodeFailed => "decode_failed",
            ErrorCode::PdfEncrypted => "pdf_encrypted",
            ErrorCode::PdfCorrupt => "pdf_corrupt",
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::Internal => "internal",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{code:?}: {message}", code = .code, message = .message)]
pub struct OcrError {
    pub code: ErrorCode,
    pub message: String,
}

impl OcrError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::UnsupportedFormat, message)
    }
    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TooLarge, message)
    }
    pub fn decode(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::DecodeFailed, message)
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }
}

pub type Result<T> = std::result::Result<T, OcrError>;
