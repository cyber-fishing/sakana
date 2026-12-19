#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

PROFILE="${SAKANA_PROFILE:-release}"
SPARKLE_DIR="${SAKANA_SPARKLE_DIR:-$ROOT/target/sparkle/2.11.0}"
bash "$ROOT/scripts/fetch-sparkle.sh" "$SPARKLE_DIR"
SPARKLE_DIR="$(cd "$SPARKLE_DIR" && pwd)"
export SAKANA_SPARKLE_DIR="$SPARKLE_DIR"
if /usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$ROOT/macos/Info.plist" 2>/dev/null | grep -q 'SPARKLE_PUBLIC_KEY_PENDING'; then
  echo 'Refusing to build an updater-enabled app without its Sparkle EdDSA public key' >&2
  exit 1
fi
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
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources" "$APP_DIR/Contents/Frameworks"
cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/sakana"
cp "$ROOT/macos/Info.plist" "$APP_DIR/Contents/Info.plist"
ditto "$SPARKLE_DIR/Sparkle.framework" "$APP_DIR/Contents/Frameworks/Sparkle.framework"
# 测试二进制需要 target/sparkle 的相对开发路径；正式 bundle 只保留 app 内路径。
for DEV_RPATH in \
  '@loader_path/../sparkle/2.11.0' \
  '@loader_path/../../sparkle/2.11.0' \
  '@loader_path/../../../../../sparkle/2.11.0'; do
  if otool -l "$APP_DIR/Contents/MacOS/sakana" | grep -A2 LC_RPATH | grep -Fq "path $DEV_RPATH"; then
    install_name_tool -delete_rpath "$DEV_RPATH" "$APP_DIR/Contents/MacOS/sakana"
  fi
done
if command -v iconutil >/dev/null 2>&1; then
  # 在 macOS 上用 Apple 官方 iconutil 编译标准 .icns（含完整 TOC 与多倍图，确保 Finder/Spotlight/IconServices 100% 识别）
  ICONSET_TMP="$(mktemp -d "${TMPDIR:-/tmp}/sakana-iconset.XXXXXX")"
  ICONSET_DIR="$ICONSET_TMP/AppIcon.iconset"
  python3 "$ROOT/scripts/gen-macos-icon.py" --iconset "$ICONSET_DIR"
  iconutil -c icns "$ICONSET_DIR" -o "$APP_DIR/Contents/Resources/AppIcon.icns"
  rm -rf "$ICONSET_TMP"
else
  if [[ ! -f "$ROOT/macos/AppIcon.icns" ]]; then
    python3 "$ROOT/scripts/gen-macos-icon.py" "$ROOT/macos/AppIcon.icns"
  fi
  cp "$ROOT/macos/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi
chmod +x "$APP_DIR/Contents/MacOS/sakana"
touch "$APP_DIR"

if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_DIR"
  codesign --verify --deep --strict "$APP_DIR"
fi

echo "Built $APP_DIR (profile=$PROFILE)"
