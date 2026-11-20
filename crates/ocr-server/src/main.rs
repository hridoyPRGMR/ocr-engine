use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ocr_core::{Engine, EngineConfig, Limits, PdfConfig};
use ocr_server::{build_router, AppState, RateLimitConfig, ServerConfig};
use tracing::{error, info};

fn env_parse<T: std::str::FromStr>(name: &str, default: T) -> T {
    match std::env::var(name) {
        Ok(v) => v.parse().unwrap_or_else(|_| {
            eprintln!("invalid value for {name}: {v}");
            std::process::exit(2)
        }),
        Err(_) => default,
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=info".into()),
        )
        .init();

    let models_dir =
        PathBuf::from(std::env::var("OCR_MODELS_DIR").unwrap_or_else(|_| "models".into()));
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let max_pixels: u64 = env_parse("OCR_MAX_PIXELS", 40_000_000);
    let max_pages: usize = env_parse("OCR_MAX_PAGES", 20);
    let limits = RateLimitConfig::from_env(|k| std::env::var(k).ok()).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    let cfg = ServerConfig {
        max_body_bytes: env_parse("OCR_MAX_BODY_BYTES", 10 * 1024 * 1024),
        max_pixels,
        max_pages,
        inference_slots: env_parse("OCR_INFERENCE_SLOTS", cpus),
        api_keys: ServerConfig::parse_api_keys(&std::env::var("OCR_API_KEYS").unwrap_or_default()),
        limits,
    };
    if cfg.api_keys.is_empty() {
        error!("OCR_API_KEYS is empty: every /v1/ocr request will be rejected (401). Format: name1:secret1,name2:secret2");
    }

    let started = std::time::Instant::now();
    let engine = Engine::new(EngineConfig {
        detection_model: models_dir.join("text-detection.onnx"),
        recognition_model: models_dir.join("text-recognition.onnx"),
        profiles_path: std::env::var("OCR_PROFILES_PATH").ok().map(PathBuf::from),
        limits: Limits {
            max_pixels,
            max_pages,
        },
        pdf: PdfConfig {
            pdfium_path: std::env::var("OCR_PDFIUM_PATH").ok().map(PathBuf::from),
            render_dpi: env_parse("OCR_PDF_DPI", 200.0),
        },
    })
    .unwrap_or_else(|e| {
        error!(error = %e, "failed to load models (run scripts/download-models.sh)");
        std::process::exit(1)
    });
    info!(
        model_version = engine.model_version(),
        load_ms = started.elapsed().as_millis() as u64,
        "models loaded"
    );

    if !engine.pdf_supported() {
        tracing::warn!("PDF support is disabled (libpdfium not loaded); images are still served");
    }
    let addr: SocketAddr = std::env::var("OCR_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8080".into())
        .parse()
        .unwrap_or_else(|e| {
            eprintln!("invalid OCR_BIND: {e}");
            std::process::exit(2)
        });
    let state = Arc::new(AppState::new(engine, cfg));
    state
        .guard
        .spawn_cleanup(std::time::Duration::from_secs(30));
    let l = &state.config.limits;
    info!(
        per_key = ?l.per_key, per_ip = ?l.per_ip, auth_failures_per_ip = ?l.auth_failures_per_ip,
        overrides = l.per_key_overrides.len(), trust_forwarded_for = l.trust_forwarded_for,
        "rate limits"
    );
    if l.trust_forwarded_for {
        tracing::warn!("OCR_TRUST_FORWARDED_FOR=true: the server must only be reachable through the trusted ingress, otherwise clients can spoof their IP");
    }
    info!(%addr, slots = state.config.inference_slots, "listening");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
    .expect("server");
}
