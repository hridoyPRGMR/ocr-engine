#!/usr/bin/env bash
# Downloads the ocrs text detection and recognition models into models/.
#
# NOTE: the legacy `.rten` flatbuffer files are no longer published (HTTP 403);
# ocrs 0.14 / rten 0.28 load the `.onnx` files directly, so those are fetched.
# The upstream docs say URL stability is not guaranteed - host your own copy
# for production builds and override with the *_URL variables below.
set -euo pipefail
cd "$(dirname "$0")/.."
BASE="${OCR_MODELS_BASE_URL:-https://ocrs-models.s3-accelerate.amazonaws.com}"
DETECTION_URL="${DETECTION_URL:-$BASE/text-detection.onnx}"
RECOGNITION_URL="${RECOGNITION_URL:-$BASE/text-recognition.onnx}"
mkdir -p models
for pair in "text-detection.onnx|$DETECTION_URL" "text-recognition.onnx|$RECOGNITION_URL"; do
  name="${pair%%|*}"; url="${pair#*|}"
  if [ -s "models/$name" ] && [ -z "${FORCE:-}" ]; then echo "models/$name exists (FORCE=1 to re-download)"; continue; fi
  echo "Downloading $url"
  curl -fL --retry 3 "$url" -o "models/$name.tmp"
  mv "models/$name.tmp" "models/$name"
done
ls -l models
