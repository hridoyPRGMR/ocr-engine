# ocr-engine

A generic, stateless OCR service and library in Rust. It turns an **image into positioned text**
(pages -> lines -> columns -> words, with bounding boxes). Design: section 2-4 of the AI Financial
Copilot hybrid OCR plan.

**Inputs:** images (JPEG, PNG, WebP, TIFF) and, since Phase 2, **PDF** (digital, scanned or mixed;
per-page text-layer extraction or OCR, via pdfium). HEIC is detected and rejected with
`unsupported_format`. If `libpdfium` is not installed the engine still starts and serves images; PDFs
then return `unsupported_format` and `/v1/health` / `/v1/info` report PDF as unavailable.

## What it is / is not

- Is: file-type detection, limits, EXIF orientation, profile-driven preprocessing, text recognition
  with [`ocrs`](https://crates.io/crates/ocrs) (on `rten`), line/column reconstruction, JSON/plain text.
- Is not: anything domain-specific. No receipt, invoice, "total", "merchant" or "VAT" logic lives here;
  consuming apps do that on top of the `OcrDocument`.
- Stateless: uploaded files and results are never written to disk. English text only.

## Layout

```
crates/ocr-core     library: formats, decode, pdf (pdfium), preprocess, recognize (ocrs), layout. No HTTP.
crates/ocr-server   axum service (POST /v1/ocr, GET /v1/health, GET /v1/info)
crates/ocr-cli      `ocr <file> [--profile ..] [--format json|text] [--pdf-mode ..] [--pages ..]`
config/profiles.toml  preprocessing profiles (embedded as defaults, overridable)
scripts/download-models.sh
scripts/download-pdfium.sh  pinned prebuilt libpdfium -> vendor/pdfium/ (gitignored)
openapi.yaml        the API contract
```

## Run locally

```sh
./scripts/download-models.sh            # -> models/text-detection.onnx, text-recognition.onnx
./scripts/download-pdfium.sh            # -> vendor/pdfium/lib/libpdfium.so (optional; enables PDF)
cargo build --release                   # ALWAYS use release: debug builds of ocrs/rten are extremely slow

./target/release/ocr tests/fixtures/sample-report.png --format text
./target/release/ocr tests/fixtures/sample-report.png --profile receipt --words   # JSON with words
cargo run --release -p ocr-core --example make_pdf_fixtures    # writes tests/fixtures/*.pdf
./target/release/ocr tests/fixtures/mixed.pdf --format text --pdf-mode auto --pages 1-2

OCR_API_KEYS=app1:secret1,app2:secret2 ./target/release/ocr-server   # listens on 0.0.0.0:8080
```

Models: the legacy `.rten` files are no longer published upstream (HTTP 403). `ocrs 0.14`/`rten 0.28`
load the `.onnx` files directly, which is what the script fetches. Upstream notes the URLs are not
guaranteed stable; host your own copy for production (`OCR_MODELS_BASE_URL`, `DETECTION_URL`,
`RECOGNITION_URL` override the sources).

## Configuration (environment)

| Variable | Default | Meaning |
| :-- | :-- | :-- |
| `OCR_API_KEYS` | (empty = all `/v1/ocr` and `/v1/info` requests get 401) | `name1:secret1,name2:secret2`; the name is logged per request, never the secret |
| `OCR_RATE_LIMIT_PER_KEY` | `60/min:10` | default per-API-key limit on `/v1/ocr` (token bucket keyed by key *name*). Format `N/sec`, `N/min` or `N/hour`, optional `:burst` (bucket size, default `N`). `0` or `off` disables |
| `OCR_RATE_LIMIT_OVERRIDES` | (none) | per-key overrides, `name:rate[,name:rate]`, e.g. `copilot:120/min,batch:30/min:5`, `batch:off`. A name not in `OCR_API_KEYS` logs a warning |
| `OCR_RATE_LIMIT_PER_IP` | `120/min:30` | per-client-IP limit on every route **except `/v1/health`**, applied before authentication |
| `OCR_AUTH_FAILURES_PER_IP` | `10/min:10` | failed authentications per client IP. When the bucket is exhausted the IP is locked out (429 on every route except health) until the bucket would be completely refilled (`burst / rate`, 1 min by default). `off` disables |
| `OCR_TRUST_FORWARDED_FOR` | `false` | see "Rate limiting" below |
| `OCR_MODELS_DIR` | `models` | directory with the two `.onnx` models |
| `OCR_PROFILES_PATH` | embedded `config/profiles.toml` | TOML file replacing the profiles |
| `OCR_BIND` | `0.0.0.0:8080` | listen address |
| `OCR_MAX_BODY_BYTES` | `10485760` (10 MB) | max upload size |
| `OCR_MAX_PIXELS` | `40000000` (40 MP) | max decoded pixels (decompression-bomb guard, checked from the header before decoding) |
| `OCR_INFERENCE_SLOTS` | CPU count | concurrent inference slots (semaphore); inference runs on `spawn_blocking`; extra requests wait |
| `RUST_LOG` | `info` | log filter. Logs are JSON, with per-stage timings (decode/pdf/preprocess/recognize/layout) and a per-page `pdf page` line and API key name |

| `OCR_PDFIUM_PATH` | `vendor/pdfium`, then the system loader | libpdfium **file or directory** (a directory is searched for `libpdfium.so` and `lib/libpdfium.so`). If set but unloadable, PDF is disabled (warning logged), the server still starts |
| `OCR_MAX_PAGES` | `20` | max pages processed per PDF (after the `pages` option); more -> `too_large` |
| `OCR_PDF_DPI` | `200` | rasterization DPI for scanned pages, and the unit of all PDF coordinates (see below) |

## Rate limiting and authentication

- `/v1/health` is open (Container Apps probes) and returns only `status`, `modelsLoaded`, `pdfSupported`.
  It is neither authenticated nor rate limited.
- `/v1/ocr` and `/v1/info` require a valid `X-Api-Key` (checked before the body is read).
- Order of checks: per-IP lockout and per-IP limit -> authentication -> per-key limit (`/v1/ocr` only).
  Failed authentications are counted per IP; too many and that IP gets `429` for everything but
  health until the lockout ends.
- Over-limit responses: `429`, `{ "error": { "code": "rate_limited", "message": ... } }` and a
  `Retry-After` header (whole seconds, >= 1). Warn logs carry the key name or client IP (never the
  secret) and are themselves throttled to one line per key/IP per minute.
- Buckets are token buckets ([`governor`](https://crates.io/crates/governor)). Malformed values in any
  `OCR_RATE_LIMIT_*` / `OCR_AUTH_FAILURES_PER_IP` / `OCR_TRUST_FORWARDED_FOR` variable make the server
  exit with status 2 and a message naming the variable.
- Memory: IP buckets are evicted by a sweep every 30 s once idle (fully refilled), so a spray of
  distinct IPs cannot grow state beyond what arrived within roughly one refill window. IPv6 clients are
  keyed by their /64 prefix.

**Client IP.** By default the socket peer address. With `OCR_TRUST_FORWARDED_FOR=true` the
**right-most** `X-Forwarded-For` entry is used (falling back to the peer address if the header is missing
or unparseable). The right-most entry is the one appended by the nearest proxy (the ingress); entries to
its left are supplied by the client and can be forged, so they are never used. Enable it only when the
service is reachable *exclusively* through a proxy that appends the real client address, e.g.
**Azure Container Apps** (Envoy ingress). Behind such an ingress without it, every request shares the
ingress's address as peer and the per-IP limits would throttle all clients together. Never enable it
on a directly exposed server: any client could then pick its own IP. If more than one trusted proxy
sits in front, the right-most entry is the nearest proxy's, not the client's.

**Limits are per replica.** State is in memory and not shared, so the effective cluster-wide limit is
`limit x replicas` (and a client load-balanced across replicas is counted separately on each). Cap the
maximum replica count in Container Apps (scale rule `maxReplicas`) so the worst case stays bounded.

## PDF support

pdfium is loaded dynamically at startup (BSD-3/Apache-2.0 via
[`pdfium-render`](https://crates.io/crates/pdfium-render) 0.9.5; no AGPL/MuPDF code).
`./scripts/download-pdfium.sh` fetches the pinned prebuilt
[bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) release **chromium/8125**
(`pdfium-linux-x64.tgz`, sha256 verified) into `vendor/pdfium/` (gitignored). The pin matches the
pdfium API that `pdfium-render` 0.9.5 binds (`pdfium_8125`); change both together. Env for the script:
`PDFIUM_VERSION`, `PDFIUM_TARGET` (e.g. `linux-arm64`), `PDFIUM_DEST`, `PDFIUM_SHA256`, `FORCE=1`.

**Per-page path (`pdfMode`, default `auto`).** Decided independently for every page, so mixed PDFs work:

| `pdfMode` | behaviour | page `source` |
| :-- | :-- | :-- |
| `auto` | text layer if it has >= 20 non-whitespace characters, otherwise rasterize + OCR | `pdf_text` / `pdf_ocr` |
| `text-only` | text layer only; a page without text returns no lines | `pdf_text` |
| `ocr-only` | always rasterize + OCR (existing preprocess profile -> ocrs -> layout) | `pdf_ocr` |

Text-layer words come from pdfium's character boxes (grouped into words by whitespace, wide gaps and
line changes), then go through the same line/column reconstruction as OCR output. Their confidence is
`1.0` (so `averageConfidence`/`minConfidence` are `1.0` on `pdf_text` pages and `null` on `pdf_ocr`
pages, as the recognizer reports none). Invisible-text layers (searchable scans) count as text.
Limitations: vertical or rotated-glyph text is split into per-character words; there is no password
option (encrypted PDFs are rejected).

**Coordinates.** All boxes, and the page `width`/`height`, are **pixels at the page's `dpi`**
(returned on each PDF page): `1 PDF point = dpi/72 px`, origin top-left (Y flipped), page `/Rotate`
and crop box applied, i.e. exactly the rendered page. The text-layer and OCR paths therefore use the
same unit, and a pixel grid you render yourself at that DPI lines up with the boxes. `dpi` is
`OCR_PDF_DPI` (default 200) unless a page would exceed `OCR_MAX_PIXELS`, in which case it is reduced
for that page (on both paths). Images have `dpi: null`.

**Pages.** `pages` is 1-based: `2`, `1-3`, `1,3-4` (sorted, deduplicated). A page past the end of the
document is `invalid_request`. `page.index` is the 0-based page number in the **source** document
(so `pages=2` yields `index: 1`). `line.index` is unique and ascending across the whole result.
`plainText` joins pages with a blank line. `maxPages` (`OCR_MAX_PAGES`) applies to the number of pages
actually selected; a larger request is `too_large` (HTTP 413) - use `pages` to select a slice.

**Concurrency.** pdfium is not thread-safe. `pdfium-render`'s `thread_safe` feature serializes every
FFI call, and the engine additionally holds a process-wide lock for each multi-call sequence (open,
extract/render one page, close) - never during OCR, so inference on one request does not block
pdfium work of another. PDF work runs on `spawn_blocking` threads and inside the inference-slot
semaphore, never on the async runtime. Nothing is written to disk (documents are opened from memory).

## API

Full contract: [`openapi.yaml`](openapi.yaml). Auth: `X-Api-Key` on `/v1/ocr` and `/v1/info`; only `/v1/health` is open.

```sh
# raw body
curl -s -H 'X-Api-Key: secret1' --data-binary @tests/fixtures/sample-report.png \
  'http://localhost:8080/v1/ocr?profile=receipt&includePlainText=true'

# multipart, word-level boxes
curl -s -H 'X-Api-Key: secret1' -F file=@scan.jpg -F granularity=words -F profile=photo \
  http://localhost:8080/v1/ocr

curl -s http://localhost:8080/v1/health   # {"modelsLoaded":true,"pdfSupported":true,"status":"ok"}
curl -s -H 'X-Api-Key: secret1' http://localhost:8080/v1/info
```

```sh
# PDF: only pages 1 and 3-4, force OCR
curl -s -H 'X-Api-Key: secret1' --data-binary @statement.pdf \
  'http://localhost:8080/v1/ocr?pages=1,3-4&pdfMode=ocr-only&includePlainText=true'
```

Options: `profile` (document|receipt|photo|custom), `granularity` (lines|words), `includePlainText`,
`minConfidence` (0-1, default 0.80), and for PDFs `pdfMode` (auto|text-only|ocr-only), `pages`
(ranges, 1-based). `pages`/`pdfMode` are validated for every request but have no effect on images.

Errors are always `{ "error": { "code", "message" } }`:

| code | HTTP | when |
| :-- | :-- | :-- |
| `unauthorized` | 401 | missing/invalid key |
| `rate_limited` | 429 | per-key or per-IP limit exceeded, or IP locked out after repeated failed auth; `Retry-After` header in seconds |
| `invalid_request` | 400 | bad option, unknown profile, empty body, bad multipart |
| `unsupported_format` | 415 | unknown type, HEIC, or PDF while libpdfium is not loaded |
| `too_large` | 413 | body over byte limit, image/PDF page over pixel limit (PDF pages shrink DPI instead), PDF over `maxPages` |
| `decode_failed` | 422 | corrupt image |
| `pdf_encrypted` | 422 | password-protected / encrypted PDF |
| `pdf_corrupt` | 422 | PDF that cannot be parsed (truncated, no pages, unreadable page) |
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

`config/profiles.toml` (embedded; override with `OCR_PROFILES_PATH`). Order: downscale (or, for small
images, optional upscale via `upscale_min_short_side`) -> grayscale -> contrast stretch -> adaptive threshold -> deskew. Implemented: downscale,
grayscale, percentile contrast, local-mean adaptive threshold (off by default, can hurt clean
images), projection-profile deskew (+/- a configurable angle; reported boxes are then in the
deskewed image's coordinates, same canvas size). **`perspective` is a reserved no-op** (a warning is
logged if enabled). Contrast/threshold/deskew imply grayscale. Boxes are always mapped back from the
downscaled/upscaled image to the EXIF-oriented original size (so upscaling does not change the
coordinate system; the deskew caveat above still applies).

## Layout reconstruction

Words are grouped into lines by vertical-centre tolerance (0.5 x median word height), sorted left to
right, and split into columns where the horizontal gap exceeds `column_gap` (per profile) x median word
height. With a profile's `slope_aware = true` (receipt, photo) the grouping instead follows the local text
baseline angle, estimated from the recogniser's own text lines and interpolated down the page, so rows of
tilted or perspective-distorted photos stay together (a word's perpendicular offset from its line, not
its raw Y, is compared). Lines are numbered across the document. `line.text` pads between columns proportionally to the
gap. `rotationDegrees` is the clockwise EXIF rotation that was applied; it is not a deskew angle.
Block/paragraph grouping from section 3.4 is not implemented yet.

## Observability

Structured `tracing` logs with per-stage timings. Full OpenTelemetry export (traces and metrics,
per-key usage metrics) and per-key rate limits are **not implemented yet** (planned).

## Docker

```sh
docker build -t ocr-engine:0.1.0 .
docker run --rm -p 8080:8080 -e OCR_API_KEYS=app1:secret1 ocr-engine:0.1.0
```

Multi-stage release build, models and the pinned libpdfium downloaded at build time
(`OCR_PDFIUM_PATH=/app/pdfium/libpdfium.so`), non-root user, port 8080.

## Tests

```sh
cargo test                                   # unit tests: layout, magic bytes, decode, preprocess, server
OCR_E2E=1 cargo test --release -p ocr-core --test e2e_fixture --test e2e_pdf   # needs models + libpdfium
```

PDF fixtures (digital, scanned, mixed, rotated, encrypted, truncated, 25-page) are generated in code
with `lopdf` (dev-dependency only; `crates/ocr-core/tests/support/pdf_fixtures.rs`); the scanned page
embeds `sample-report.png`. `cargo run --release -p ocr-core --example make_pdf_fixtures` writes
them to `tests/fixtures/`.

The fixture `tests/fixtures/sample-report.png` is synthetic, generated by
`cargo run -p ocr-core --example make_fixture -- <font.ttf> <out.png>`.
