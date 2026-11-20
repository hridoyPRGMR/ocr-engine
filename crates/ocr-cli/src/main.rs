use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use ocr_core::{Engine, EngineConfig, Granularity, Limits, OcrOptions};

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Json,
    Text,
}

/// Run OCR on an image file and print the result.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Input image (JPEG, PNG, WebP, TIFF).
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
    /// Max decoded pixels.
    #[arg(long, env = "OCR_MAX_PIXELS", default_value_t = 40_000_000)]
    max_pixels: u64,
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
        },
    )?;
    match a.format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&doc)?),
        Format::Text => println!("{}", doc.plain_text.unwrap_or_default()),
    }
    Ok(())
}
