use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use ocr_core::{
    Engine, EngineConfig, Granularity, Limits, OcrOptions, PageSelection, PdfConfig, PdfMode,
};

#[derive(Clone, Copy, ValueEnum)]
enum PdfModeArg {
    Auto,
    TextOnly,
    OcrOnly,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Json,
    Text,
}

/// Run OCR on an image or PDF file and print the result.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Input file (JPEG, PNG, WebP, TIFF, or PDF when libpdfium is available).
    file: PathBuf,
    /// Preprocessing profile (document, receipt, photo, or custom).
    #[arg(long, default_value = "document")]
    profile: String,
    #[arg(long, value_enum, default_value = "json")]
    format: Format,
    /// Include word-level boxes in JSON output.
    #[arg(long)]
    words: bool,
    #[arg(long, default_value_t = 0.80)]
    min_confidence: f32,
    /// Directory containing text-detection.onnx and text-recognition.onnx.
    #[arg(long, env = "OCR_MODELS_DIR", default_value = "models")]
    models_dir: PathBuf,
    /// Optional profiles TOML overriding the embedded defaults.
    #[arg(long, env = "OCR_PROFILES_PATH")]
    profiles: Option<PathBuf>,
    /// Max decoded pixels (per image / rasterized PDF page).
    #[arg(long, env = "OCR_MAX_PIXELS", default_value_t = 40_000_000)]
    max_pixels: u64,
    /// PDF: how each page is read.
    #[arg(long, value_enum, default_value = "auto")]
    pdf_mode: PdfModeArg,
    /// PDF: 1-based pages to process, e.g. `2`, `1-3`, `1,3-4` (default: all).
    #[arg(long)]
    pages: Option<String>,
    /// PDF: max pages processed.
    #[arg(long, env = "OCR_MAX_PAGES", default_value_t = 20)]
    max_pages: usize,
    /// libpdfium file or directory (default: vendor/pdfium, then the system loader).
    #[arg(long, env = "OCR_PDFIUM_PATH")]
    pdfium_path: Option<PathBuf>,
    /// PDF: rasterization DPI (also the unit of PDF page coordinates).
    #[arg(long, env = "OCR_PDF_DPI", default_value_t = 200.0)]
    pdf_dpi: f32,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let a = Args::parse();
    match run(&a) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(a: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read(&a.file)?;
    let engine = Engine::new(EngineConfig {
        detection_model: a.models_dir.join("text-detection.onnx"),
        recognition_model: a.models_dir.join("text-recognition.onnx"),
        profiles_path: a.profiles.clone(),
        limits: Limits {
            max_pixels: a.max_pixels,
            max_pages: a.max_pages,
        },
        pdf: PdfConfig {
            pdfium_path: a.pdfium_path.clone(),
            render_dpi: a.pdf_dpi,
        },
    })?;
    let doc = engine.process(
        &data,
        &OcrOptions {
            profile: a.profile.clone(),
            granularity: if a.words {
                Granularity::Words
            } else {
                Granularity::Lines
            },
            include_plain_text: matches!(a.format, Format::Text),
            min_confidence: a.min_confidence,
            pdf_mode: match a.pdf_mode {
                PdfModeArg::Auto => PdfMode::Auto,
                PdfModeArg::TextOnly => PdfMode::TextOnly,
                PdfModeArg::OcrOnly => PdfMode::OcrOnly,
            },
            pages: a.pages.as_deref().map(PageSelection::parse).transpose()?,
        },
    )?;
    match a.format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&doc)?),
        Format::Text => println!("{}", doc.plain_text.unwrap_or_default()),
    }
    Ok(())
}
