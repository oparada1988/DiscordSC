#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

ARCH="$(uname -m)"
PLATFORM="linux-${ARCH}"
VERSION="$(python3 -c "import json; print(json.load(open('manifest.json'))['version'])")"

echo "[Ballista Discord] Building release binary for ${PLATFORM}..."
cargo build --release

mkdir -p "bin/${PLATFORM}" dist assets
cp "target/release/ballista-discord" "bin/${PLATFORM}/ballista-discord"
chmod +x "bin/${PLATFORM}/ballista-discord"

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT
PKG_ROOT="${STAGE_DIR}/com_oparada_BallistaDiscord"
mkdir -p "${PKG_ROOT}/bin/${PLATFORM}" "${PKG_ROOT}/assets"

cp manifest.json LICENSE README.md "${PKG_ROOT}/"
cp "bin/${PLATFORM}/ballista-discord" "${PKG_ROOT}/bin/${PLATFORM}/ballista-discord"
if compgen -G "assets/*.png" > /dev/null || compgen -G "assets/*.svg" > /dev/null; then
  cp assets/*.png assets/*.svg "${PKG_ROOT}/assets/" 2>/dev/null || true
fi
if [ -d "assets/animations" ] && compgen -G "assets/animations/*.gif" > /dev/null; then
  mkdir -p "${PKG_ROOT}/assets/animations"
  cp assets/animations/*.gif "${PKG_ROOT}/assets/animations/"
fi

OUT_ZIP="${SCRIPT_DIR}/dist/Ballista-Discord-v${VERSION}-${PLATFORM}.zip"
rm -f "$OUT_ZIP"
(cd "$STAGE_DIR" && zip -qr "$OUT_ZIP" "com_oparada_BallistaDiscord")

echo "[Ballista Discord] Built package: ${OUT_ZIP}"
