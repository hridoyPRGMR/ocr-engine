//! HTTP wrapper around `ocr-core`.

use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ocr_core::{
    Engine, ErrorCode, Granularity, OcrError, OcrOptions, DETECTED_UNSUPPORTED_FORMATS,
    ENGINE_VERSION, SUPPORTED_FORMATS,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;
use tower_http::catch_panic::CatchPanicLayer;
use tracing::{error, info, warn};

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub max_body_bytes: usize,
    pub max_pixels: u64,
    pub inference_slots: usize,
    /// key name -> secret
    pub api_keys: Vec<(String, String)>,
}

impl ServerConfig {
    /// Parse `name1:secret1,name2:secret2`. Entries without a colon are ignored.
    pub fn parse_api_keys(s: &str) -> Vec<(String, String)> {
        s.split(',')
            .filter_map(|e| {
                let (n, k) = e.trim().split_once(':')?;
                (!n.is_empty() && !k.is_empty()).then(|| (n.to_string(), k.to_string()))
            })
            .collect()
    }
}

pub struct AppState {
    pub engine: Arc<Engine>,
    pub config: ServerConfig,
    slots: Arc<Semaphore>,
}

impl AppState {
    pub fn new(engine: Engine, config: ServerConfig) -> Self {
        let slots = Arc::new(Semaphore::new(config.inference_slots.max(1)));
        Self {
            engine: Arc::new(engine),
            config,
            slots,
        }
    }
}

/// API error: `{ "error": { "code", "message" } }`.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
}

impl From<OcrError> for ApiError {
    fn from(e: OcrError) -> Self {
        let status = match e.code {
            ErrorCode::UnsupportedFormat => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ErrorCode::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ErrorCode::DecodeFailed | ErrorCode::PdfEncrypted | ErrorCode::PdfCorrupt => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            ErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
            ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };
        // Do not leak internals for 500s.
        let message = if e.code == ErrorCode::Internal {
            error!(error = %e.message, "internal error");
            "internal error".to_string()
        } else {
            e.message
        };
        ApiError::new(status, e.code.as_str(), message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": { "code": self.code, "message": self.message } })),
        )
            .into_response()
    }
}

fn panic_response(_: Box<dyn std::any::Any + Send + 'static>) -> Response {
    error!("request handler panicked");
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal error",
    )
    .into_response()
}

pub fn build_router(state: Arc<AppState>) -> Router {
    // Body limit slightly above the file limit so multipart framing does not trip it.
    let limit = state.config.max_body_bytes + 64 * 1024;
    Router::new()
        .route("/v1/ocr", post(ocr))
        .route("/v1/health", get(health))
        .route("/v1/info", get(info_handler))
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such route") })
        .layer(DefaultBodyLimit::max(limit))
        .layer(CatchPanicLayer::custom(panic_response))
        .with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    // The server only starts listening after models are loaded, so reaching here implies loaded.
    Json(json!({ "status": "ok", "modelsLoaded": true }))
}

async fn info_handler(State(s): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(json!({
        "engineVersion": ENGINE_VERSION,
        "modelVersion": s.engine.model_version(),
        "formats": { "supported": SUPPORTED_FORMATS, "detectedUnsupported": DETECTED_UNSUPPORTED_FORMATS },
        "profiles": s.engine.profile_names(),
        "limits": {
            "maxBodyBytes": s.config.max_body_bytes,
            "maxPixels": s.config.max_pixels,
            "inferenceSlots": s.config.inference_slots,
            "maxPages": null
        }
    }))
}

/// Constant-time-ish comparison (length leak only).
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn authenticate<'a>(s: &'a AppState, headers: &HeaderMap) -> Result<&'a str, ApiError> {
    let given = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut found = None;
    for (name, key) in &s.config.api_keys {
        if ct_eq(given, key) {
            found = Some(name.as_str());
        }
    }
    found.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing or invalid X-Api-Key",
        )
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    profile: Option<String>,
    granularity: Option<String>,
    include_plain_text: Option<String>,
    min_confidence: Option<String>,
    /// Reserved (PDF, later phase): accepted and ignored.
    #[allow(dead_code)]
    pages: Option<String>,
    /// Reserved (PDF, later phase): accepted and ignored.
    #[allow(dead_code)]
    pdf_mode: Option<String>,
}

impl Params {
    fn set(&mut self, k: &str, v: String) {
        match k {
            "profile" => self.profile = Some(v),
            "granularity" => self.granularity = Some(v),
            "includePlainText" => self.include_plain_text = Some(v),
            "minConfidence" => self.min_confidence = Some(v),
            "pages" => self.pages = Some(v),
            "pdfMode" => self.pdf_mode = Some(v),
            _ => {} // unknown fields are ignored (additive contract)
        }
    }

    fn into_options(self) -> Result<OcrOptions, ApiError> {
        let mut o = OcrOptions::default();
        if let Some(p) = self.profile {
            o.profile = p;
        }
        if let Some(g) = self.granularity {
            o.granularity = match g.as_str() {
                "lines" => Granularity::Lines,
                "words" => Granularity::Words,
                _ => return Err(ApiError::invalid("granularity must be `lines` or `words`")),
            };
        }
        if let Some(b) = self.include_plain_text {
            o.include_plain_text = match b.as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => {
                    return Err(ApiError::invalid(
                        "includePlainText must be `true` or `false`",
                    ))
                }
            };
        }
        if let Some(m) = self.min_confidence {
            o.min_confidence = m
                .parse::<f32>()
                .ok()
                .filter(|v| (0.0..=1.0).contains(v))
                .ok_or_else(|| {
                    ApiError::invalid("minConfidence must be a number between 0 and 1")
                })?;
        }
        Ok(o)
    }
}

/// Extract (file bytes, params) from either a raw body or multipart/form-data.
async fn read_input(
    req: Request,
    mut params: Params,
    max_bytes: usize,
) -> Result<(Bytes, Params), ApiError> {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/form-data"));
    let too_big = || {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!("request body exceeds {max_bytes} bytes"),
        )
    };
    if is_multipart {
        let mut mp = Multipart::from_request(req, &())
            .await
            .map_err(|e| ApiError::invalid(format!("bad multipart body: {e}")))?;
        let mut file = None;
        while let Some(field) = mp
            .next_field()
            .await
            .map_err(|e| ApiError::invalid(format!("bad multipart body: {e}")))?
        {
            let name = field.name().unwrap_or("").to_string();
            if name == "file" {
                let b = field.bytes().await.map_err(|_| too_big())?;
                file = Some(b);
            } else {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError::invalid(format!("bad form field `{name}`: {e}")))?;
                params.set(&name, v);
            }
        }
        let file = file.ok_or_else(|| ApiError::invalid("multipart body needs a `file` part"))?;
        Ok((file, params))
    } else {
        let b = Bytes::from_request(req, &()).await.map_err(|_| too_big())?;
        Ok((b, params))
    }
}

async fn ocr(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<Params>,
    req: Request,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let key_name = match authenticate(&s, &headers) {
        Ok(n) => n.to_string(),
        Err(e) => {
            warn!("rejected request: invalid api key");
            return Err(e);
        }
    };
    let (body, params) = read_input(req, q, s.config.max_body_bytes).await?;
    if body.len() > s.config.max_body_bytes {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!(
                "file is {} bytes, limit is {}",
                body.len(),
                s.config.max_body_bytes
            ),
        ));
    }
    if body.is_empty() {
        return Err(ApiError::invalid("empty body"));
    }
    let opts = params.into_options()?;

    // Concurrency slot: wait for a free inference slot rather than oversubscribing the CPU.
    let permit =
        s.slots.clone().acquire_owned().await.map_err(|_| {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "internal", "shutting down")
        })?;
    let engine = s.engine.clone();
    let bytes = body.len();
    let profile = opts.profile.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit; // released when inference ends
        engine.process_timed(&body, &opts)
    })
    .await;

    let outcome = match result {
        Ok(r) => r,
        Err(join_err) => {
            // A panic inside inference: report it, keep serving.
            error!(api_key = %key_name, error = %join_err, "inference task panicked");
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "internal error",
            ));
        }
    };
    match outcome {
        Ok((doc, t)) => {
            info!(
                api_key = %key_name, profile = %profile, bytes,
                decode_ms = t.decode_ms, preprocess_ms = t.preprocess_ms,
                recognize_ms = t.recognize_ms, layout_ms = t.layout_ms,
                total_ms = started.elapsed().as_millis() as u64,
                lines = doc.pages[0].lines.len(), status = 200, "ocr ok"
            );
            Ok(Json(doc).into_response())
        }
        Err(e) => {
            warn!(api_key = %key_name, code = e.code.as_str(), total_ms = started.elapsed().as_millis() as u64, "ocr failed");
            Err(e.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_api_keys() {
        let k = ServerConfig::parse_api_keys("app1:s1, app2:s:2 ,bad,:x,y:");
        assert_eq!(
            k,
            vec![("app1".into(), "s1".into()), ("app2".into(), "s:2".into())]
        );
    }

    #[test]
    fn params_validation() {
        let mut p = Params::default();
        p.set("granularity", "words".into());
        p.set("minConfidence", "0.5".into());
        let o = p.into_options().unwrap();
        assert_eq!(o.granularity, Granularity::Words);
        let mut bad = Params::default();
        bad.set("minConfidence", "2".into());
        assert!(bad.into_options().is_err());
    }

    #[tokio::test]
    async fn panics_become_json_500_and_server_survives() {
        use axum::body::Body;
        use axum::http::Request as HttpRequest;
        use tower::ServiceExt;
        let app = Router::new()
            .route("/boom", get(|| async { panic!("boom") }))
            .route("/ok", get(|| async { "ok" }))
            .layer(CatchPanicLayer::custom(panic_response));
        let r = app
            .clone()
            .oneshot(HttpRequest::get("/boom").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("\"code\":\"internal\""));
        let r = app
            .oneshot(HttpRequest::get("/ok").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
}
