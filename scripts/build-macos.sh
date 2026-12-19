#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

PROFILE="${SAKANA_PROFILE:-release}"
if [[ "$PROFILE" == "debug" ]]; then
  cargo build --locked -p sakana
  BIN_PATH="$ROOT/target/debug/sakana"
else
  cargo build --release --locked -p sakana
  BIN_PATH="$ROOT/target/release/sakana"
fi

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$ROOT/macos/Info.plist"
fi

APP_DIR="$ROOT/dist/sakana.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/sakana"
cp "$ROOT/macos/Info.plist" "$APP_DIR/Contents/Info.plist"
if [[ ! -f "$ROOT/macos/AppIcon.icns" ]]; then
  python3 "$ROOT/scripts/gen-macos-icon.py" "$ROOT/macos/AppIcon.icns"
fi
cp "$ROOT/macos/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
chmod +x "$APP_DIR/Contents/MacOS/sakana"

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
fi

echo "Built $APP_DIR (profile=$PROFILE)"
