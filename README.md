# ocr-engine

A generic, stateless OCR service and library in Rust. It turns an **image into positioned text**
(pages -> lines -> columns -> words, with bounding boxes). Design: section 2-4 of the AI Financial
Copilot hybrid OCR plan.

**Phase 1 scope: images only** (JPEG, PNG, WebP, TIFF). PDF and HEIC are detected and rejected with
`unsupported_format`; PDF support is Phase 2.

## What it is / is not

- Is: file-type detection, limits, EXIF orientation, profile-driven preprocessing, text recognition
  with [`ocrs`](https://crates.io/crates/ocrs) (on `rten`), line/column reconstruction, JSON/plain text.
- Is not: anything domain-specific. No receipt, invoice, "total", "merchant" or "VAT" logic lives here;
  consuming apps do that on top of the `OcrDocument`.
- Stateless: uploaded files and results are never written to disk. English text only.

## Layout

```
crates/ocr-core     library: formats, decode, preprocess, recognize (ocrs), layout. No HTTP.
crates/ocr-server   axum service (POST /v1/ocr, GET /v1/health, GET /v1/info)
crates/ocr-cli      `ocr <file> [--profile ..] [--format json|text]`
config/profiles.toml  preprocessing profiles (embedded as defaults, overridable)
scripts/download-models.sh
openapi.yaml        the API contract
```

## Run locally

```sh
./scripts/download-models.sh            # -> models/text-detection.onnx, text-recognition.onnx
cargo build --release                   # ALWAYS use release: debug builds of ocrs/rten are extremely slow

./target/release/ocr tests/fixtures/sample-report.png --format text
./target/release/ocr tests/fixtures/sample-report.png --profile receipt --words   # JSON with words

OCR_API_KEYS=app1:secret1,app2:secret2 ./target/release/ocr-server   # listens on 0.0.0.0:8080
```

Models: the legacy `.rten` files are no longer published upstream (HTTP 403). `ocrs 0.14`/`rten 0.28`
load the `.onnx` files directly, which is what the script fetches. Upstream notes the URLs are not
guaranteed stable; host your own copy for production (`OCR_MODELS_BASE_URL`, `DETECTION_URL`,
`RECOGNITION_URL` override the sources).

## Configuration (environment)

| Variable | Default | Meaning |
| :-- | :-- | :-- |
| `OCR_API_KEYS` | (empty = all `/v1/ocr` requests get 401) | `name1:secret1,name2:secret2`; the name is logged per request, never the secret |
| `OCR_MODELS_DIR` | `models` | directory with the two `.onnx` models |
| `OCR_PROFILES_PATH` | embedded `config/profiles.toml` | TOML file replacing the profiles |
| `OCR_BIND` | `0.0.0.0:8080` | listen address |
| `OCR_MAX_BODY_BYTES` | `10485760` (10 MB) | max upload size |
| `OCR_MAX_PIXELS` | `40000000` (40 MP) | max decoded pixels (decompression-bomb guard, checked from the header before decoding) |
| `OCR_INFERENCE_SLOTS` | CPU count | concurrent inference slots (semaphore); inference runs on `spawn_blocking`; extra requests wait |
| `RUST_LOG` | `info` | log filter. Logs are JSON, with per-stage timings (decode/preprocess/recognize/layout) and API key name |

`maxPages`/`pages`/`pdfMode` are reserved for PDF support (Phase 2) and accepted but ignored.

## API

Full contract: [`openapi.yaml`](openapi.yaml). Auth: `X-Api-Key` on `/v1/ocr` (health and info are open).

```sh
# raw body
curl -s -H 'X-Api-Key: secret1' --data-binary @tests/fixtures/sample-report.png \
  'http://localhost:8080/v1/ocr?profile=receipt&includePlainText=true'

# multipart, word-level boxes
curl -s -H 'X-Api-Key: secret1' -F file=@scan.jpg -F granularity=words -F profile=photo \
  http://localhost:8080/v1/ocr

curl -s http://localhost:8080/v1/health   # {"modelsLoaded":true,"status":"ok"}
curl -s http://localhost:8080/v1/info
```

Options: `profile` (document|receipt|photo|custom), `granularity` (lines|words), `includePlainText`,
`minConfidence` (0-1, default 0.80).

Errors are always `{ "error": { "code", "message" } }`:

| code | HTTP | when |
| :-- | :-- | :-- |
| `unauthorized` | 401 | missing/invalid key |
| `invalid_request` | 400 | bad option, unknown profile, empty body, bad multipart |
| `unsupported_format` | 415 | unknown type, PDF, HEIC |
| `too_large` | 413 | body over byte limit or image over pixel limit |
| `decode_failed` | 422 | corrupt image |
| `pdf_encrypted`, `pdf_corrupt` | 422 | reserved (Phase 2) |
| `internal` | 500 | unexpected failure; handler panics are caught and the server keeps serving |

## Contract stability

Within `/v1` the engine **only adds** fields, endpoints, error codes and enum values; existing ones
never change meaning or disappear. Clients must ignore fields they do not know. Breaking changes go
to `/v2`.

## Confidence: important limitation

`ocrs` 0.14 does **not** expose any per-character or per-word confidence (its CTC decoder discards
probabilities). Rather than invent numbers, the engine reports **`null`**:
`page.averageConfidence`, `line.minConfidence` and `word.confidence` are `null`, and
`lowConfidenceSpans` is always `[]`. The layout code already computes min confidence / low-confidence
spans / average whenever a recognizer provides confidence (covered by unit tests), so this lights up
without a contract change if the recognizer is swapped or patched. The schema fields are therefore
**nullable** - a small deviation from the plan's example, which showed numbers. Consumers must not
rely on `minConfidence` for gating yet.

## Preprocessing profiles

`config/profiles.toml` (embedded; override with `OCR_PROFILES_PATH`). Order: downscale (never
upscales) -> grayscale -> contrast stretch -> adaptive threshold -> deskew. Implemented: downscale,
grayscale, percentile contrast, local-mean adaptive threshold (off by default, can hurt clean
images), projection-profile deskew (+/- a configurable angle; reported boxes are then in the
deskewed image's coordinates, same canvas size). **`perspective` is a reserved no-op** (a warning is
logged if enabled). Contrast/threshold/deskew imply grayscale. Boxes are always mapped back from the
downscaled image to the EXIF-oriented original size.

## Layout reconstruction

Words are grouped into lines by vertical-centre tolerance (0.5 x median word height), sorted left to
right, and split into columns where the horizontal gap exceeds `column_gap` (per profile) x median word
height. Lines are numbered across the document. `line.text` pads between columns proportionally to the
gap. `rotationDegrees` is the clockwise EXIF rotation that was applied; it is not a deskew angle.
Block/paragraph grouping from section 3.4 is not implemented in Phase 1.

## Observability

Structured `tracing` logs with per-stage timings. Full OpenTelemetry export (traces and metrics,
per-key usage metrics) and per-key rate limits are **not implemented yet** (planned).

## Docker

```sh
docker build -t ocr-engine:0.1.0 .
docker run --rm -p 8080:8080 -e OCR_API_KEYS=app1:secret1 ocr-engine:0.1.0
```

Multi-stage release build, models downloaded at build time, non-root user, port 8080.

## Tests

```sh
cargo test                                   # unit tests: layout, magic bytes, decode, preprocess, server
OCR_E2E=1 cargo test --release -p ocr-core --test e2e_fixture   # needs models
```

The fixture `tests/fixtures/sample-report.png` is synthetic, generated by
`cargo run -p ocr-core --example make_fixture -- <font.ttf> <out.png>`.
