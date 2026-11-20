//! `ocr-eval`: measure OCR accuracy against labelled images (generic engine, no receipt logic
//! in `ocr-core`; the labels and metrics live here).

mod report;
mod score;
mod text;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use clap::Parser;
use ocr_core::{Engine, EngineConfig, Limits, OcrOptions, PdfConfig};
use serde_json::json;

use report::{print_baseline, print_table, profile_report, ImageResult};
use score::{prepare_lines, score_image, ImageMetrics, Label};

/// Evaluate OCR accuracy on labelled images.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Labels file (JSONL).
    #[arg(long)]
    labels: PathBuf,
    /// Directory holding the images named in the labels (never copied anywhere).
    #[arg(long)]
    images: PathBuf,
    /// Single preprocessing profile (ignored when --profiles is given).
    #[arg(long, default_value = "receipt")]
    profile: String,
    /// Comma-separated profiles to compare.
    #[arg(long, value_delimiter = ',')]
    profiles: Vec<String>,
    /// Skip labels with `usable: false`.
    #[arg(long)]
    only_usable: bool,
    /// Evaluate only the first N labels (after filtering).
    #[arg(long)]
    limit: Option<usize>,
    /// Only labels having this quality tag (case-insensitive).
    #[arg(long)]
    filter_quality: Option<String>,
    /// Images processed concurrently. Latency includes contention when > 1.
    #[arg(long, default_value_t = 2)]
    jobs: usize,
    /// Write full results (per-image details and OCR lines) here.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Previous results JSON to compare against.
    #[arg(long)]
    baseline: Option<PathBuf>,
    #[arg(long, default_value_t = 0.80)]
    min_confidence: f32,
    #[arg(long, env = "OCR_MODELS_DIR", default_value = "models")]
    models_dir: PathBuf,
    #[arg(long, env = "OCR_PROFILES_PATH")]
    profiles_path: Option<PathBuf>,
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn load_labels(a: &Args) -> Res<Vec<Label>> {
    let raw = std::fs::read_to_string(&a.labels)
        .map_err(|e| format!("cannot read {}: {e}", a.labels.display()))?;
    let mut out = Vec::new();
    for (n, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let l: Label = serde_json::from_str(line)
            .map_err(|e| format!("{}:{}: {e}", a.labels.display(), n + 1))?;
        out.push(l);
    }
    if a.only_usable {
        out.retain(Label::is_usable);
    }
    if let Some(q) = &a.filter_quality {
        out.retain(|l| l.tags().iter().any(|t| t.eq_ignore_ascii_case(q)));
    }
    if let Some(n) = a.limit {
        out.truncate(n);
    }
    Ok(out)
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    match run(&Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(a: &Args) -> Res<()> {
    let labels = load_labels(a)?;
    if labels.is_empty() {
        return Err("no labels selected".into());
    }
    let profiles: Vec<String> = if a.profiles.is_empty() {
        vec![a.profile.clone()]
    } else {
        a.profiles.clone()
    };
    let engine = Engine::new(EngineConfig {
        detection_model: a.models_dir.join("text-detection.onnx"),
        recognition_model: a.models_dir.join("text-recognition.onnx"),
        profiles_path: a.profiles_path.clone(),
        limits: Limits::default(),
        pdf: PdfConfig::default(),
    })?;
    for p in &profiles {
        if !engine.profile_names().contains(p) {
            return Err(format!("unknown profile '{p}'").into());
        }
    }

    let tasks: Vec<(usize, &str)> = profiles
        .iter()
        .flat_map(|p| (0..labels.len()).map(move |i| (i, p.as_str())))
        .collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, ImageResult)>> = Mutex::new(Vec::new());
    let total = tasks.len();
    std::thread::scope(|s| {
        for _ in 0..a.jobs.max(1) {
            s.spawn(|| loop {
                let t = next.fetch_add(1, Ordering::SeqCst);
                let Some(&(li, profile)) = tasks.get(t) else {
                    break;
                };
                let r = eval_one(&engine, a, &labels[li], profile);
                let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!(
                    "[{n}/{total}] {} ({profile}) {:.0} ms",
                    r.image, r.latency_ms
                );
                results.lock().unwrap().push((t, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by_key(|(t, _)| *t);
    let results: Vec<ImageResult> = results.into_iter().map(|(_, r)| r).collect();

    let mut reports = BTreeMap::new();
    for p in &profiles {
        let sel: Vec<&ImageResult> = results.iter().filter(|r| &r.profile == p).collect();
        reports.insert(p.clone(), profile_report(&sel));
    }
    for p in &profiles {
        print_table(p, &reports[p]);
    }
    for r in results.iter().filter(|r| r.error.is_some()) {
        eprintln!(
            "warning: {} ({}): {}",
            r.image,
            r.profile,
            r.error.as_ref().unwrap()
        );
    }
    if let Some(b) = &a.baseline {
        let base: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(b).map_err(|e| format!("cannot read baseline: {e}"))?,
        )?;
        print_baseline(&base, &reports, &results);
    }
    if let Some(out) = &a.out {
        if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let doc = json!({
            "config": {
                "labels": a.labels, "images": a.images, "profiles": profiles,
                "only_usable": a.only_usable, "limit": a.limit,
                "filter_quality": a.filter_quality, "jobs": a.jobs,
                "min_confidence": a.min_confidence,
                "engine_version": ocr_core::ENGINE_VERSION,
                "model_version": engine.model_version(),
            },
            "profiles": reports,
            "images": results,
        });
        std::fs::write(out, serde_json::to_string_pretty(&doc)?)?;
        eprintln!("wrote {}", out.display());
    }
    Ok(())
}

fn eval_one(engine: &Engine, a: &Args, label: &Label, profile: &str) -> ImageResult {
    let mut res = ImageResult {
        image: label.image.clone(),
        profile: profile.to_string(),
        quality: label.tags(),
        usable: label.is_usable(),
        latency_ms: 0.0,
        error: None,
        metrics: ImageMetrics::default(),
        ocr_lines: vec![],
    };
    let path = a.images.join(&label.image);
    let ocr = std::fs::read(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))
        .and_then(|data| {
            let t = Instant::now();
            let r = engine.process(
                &data,
                &OcrOptions {
                    profile: profile.to_string(),
                    min_confidence: a.min_confidence,
                    ..Default::default()
                },
            );
            res.latency_ms = t.elapsed().as_secs_f64() * 1000.0;
            r.map_err(|e| e.to_string())
        });
    let lines = match &ocr {
        Ok(doc) => prepare_lines(doc),
        Err(e) => {
            res.error = Some(e.clone());
            vec![]
        }
    };
    res.metrics = score_image(label, &lines);
    res.ocr_lines = lines.into_iter().map(|l| l.text).collect();
    res
}
