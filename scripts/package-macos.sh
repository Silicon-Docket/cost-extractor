#!/usr/bin/env bash
# Builds and packages CostExtractor.app for macOS:
#   dist/CostExtractor.app/Contents/MacOS/CostExtractor
#   dist/CostExtractor.app/Contents/Resources/{tesseract-macos,trocr}
#   dist/CostExtractor-macos.zip
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SKIP_BUILD=0
NO_HANDWRITING=0
NO_ZIP=0
VERSION="${VERSION:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build) SKIP_BUILD=1 ;;
    --no-handwriting) NO_HANDWRITING=1 ;;
    --no-zip) NO_ZIP=1 ;;
    --version)
      [[ $# -ge 2 ]] || { echo "--version requires a value" >&2; exit 2; }
      VERSION="$2"
      shift
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

if [[ -z "$VERSION" ]]; then
  VERSION="$(git describe --tags --abbrev=0 2>/dev/null | sed 's/^v//' || true)"
fi
VERSION="${VERSION:-0.0.0}"

FEATURES=()
if [[ $NO_HANDWRITING -eq 0 &&
      -f vendor/trocr/encoder_model_quantized.onnx &&
      -f vendor/trocr/decoder_model_quantized.onnx &&
      -f vendor/trocr/tokenizer.json ]]; then
  FEATURES=(--features handwriting)
fi

if [[ $SKIP_BUILD -eq 0 ]]; then
  echo "Building release (features: ${FEATURES[*]:-none})..."
  cargo build --release --locked "${FEATURES[@]}"
fi

if [[ ! -x vendor/tesseract-macos/tesseract ]]; then
  echo "vendor/tesseract-macos/tesseract is missing; see README vendoring steps." >&2
  exit 1
fi

APP="dist/CostExtractor.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/release/CostExtractor" "$APP/Contents/MacOS/CostExtractor"
cp README.md "$APP/Contents/Resources/README.md"
cp -R "vendor/tesseract-macos" "$APP/Contents/Resources/tesseract-macos"

if [[ -d vendor/trocr ]]; then
  cp -R "vendor/trocr" "$APP/Contents/Resources/trocr"
else
  echo "warning: vendor/trocr not found; handwriting model not bundled." >&2
fi

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>CostExtractor</string>
  <key>CFBundleIdentifier</key><string>com.costextractor.app</string>
  <key>CFBundleName</key><string>CostExtractor</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
</dict>
</plist>
EOF

if [[ $NO_ZIP -eq 0 ]]; then
  rm -f dist/CostExtractor-macos.zip
  ditto -c -k --sequesterRsrc --keepParent "$APP" dist/CostExtractor-macos.zip
  echo "Created dist/CostExtractor-macos.zip"
fi

echo "Ready: $APP"
