#!/usr/bin/env bash
# Downloads a pinned prebuilt pdfium (BSD-3/Apache-2.0) for linux-x64 from
# https://github.com/bblanchon/pdfium-binaries into vendor/pdfium/ (gitignored).
#
# The pinned release must match the pdfium API version pdfium-render was built against
# (pdfium-render 0.9.5 -> feature `pdfium_8125` -> chromium/8125).
# Overrides: PDFIUM_VERSION (e.g. 8125), PDFIUM_TARGET (e.g. linux-arm64), PDFIUM_DEST (output dir),
#            PDFIUM_SHA256 (verify the archive checksum), FORCE=1 (re-download).
set -euo pipefail
cd "$(dirname "$0")/.."
PDFIUM_VERSION="${PDFIUM_VERSION:-8125}"
PDFIUM_TARGET="${PDFIUM_TARGET:-linux-x64}"
# Checksum of the pinned default (chromium/8125, linux-x64); other versions/targets are not verified unless PDFIUM_SHA256 is set.
if [ "$PDFIUM_VERSION/$PDFIUM_TARGET" = "8125/linux-x64" ]; then PDFIUM_SHA256="${PDFIUM_SHA256:-e1c3ce6e270cb5e0c20816b379ad9f2c1309972697c505f508de92bf5e7d6659}"; fi
DEST="${PDFIUM_DEST:-vendor/pdfium}"
LIB="$DEST/lib/libpdfium.so"
if [ -s "$LIB" ] && [ -z "${FORCE:-}" ]; then echo "$LIB exists (FORCE=1 to re-download)"; exit 0; fi
URL="https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/${PDFIUM_VERSION}/pdfium-${PDFIUM_TARGET}.tgz"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
echo "Downloading $URL"
curl -fL --retry 3 "$URL" -o "$tmp/pdfium.tgz"
if [ -n "${PDFIUM_SHA256:-}" ]; then echo "${PDFIUM_SHA256}  $tmp/pdfium.tgz" | sha256sum -c -; fi
echo "sha256: $(sha256sum "$tmp/pdfium.tgz" | cut -d' ' -f1)"
mkdir -p "$DEST"
tar -xzf "$tmp/pdfium.tgz" -C "$DEST"
ls -l "$LIB"
