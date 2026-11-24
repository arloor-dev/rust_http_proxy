#!/usr/bin/env bash
set -euo pipefail

# Package mitm-desktop into a native macOS .app bundle:
#   mitm-desktop/dist/MITM Desktop.app
# Uses only built-in macOS tools (sips, iconutil) plus Cargo.

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
APP_NAME="MITM Desktop"
BUNDLE_ID="dev.arloor.rust-http-proxy.mitm-desktop"
VERSION="$(grep -m1 '^version' "$ROOT_DIR/mitm-desktop/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
DIST_DIR="$ROOT_DIR/mitm-desktop/dist"
APP_DIR="$DIST_DIR/$APP_NAME.app"

echo "==> Building mitm-desktop (release)..."
cargo build --manifest-path "$ROOT_DIR/mitm-desktop/Cargo.toml" --release

BIN_PATH="$ROOT_DIR/mitm-desktop/target/release/mitm-desktop"
if [[ ! -f "$BIN_PATH" ]]; then
  echo "error: release binary not found at $BIN_PATH" >&2
  exit 1
fi

echo "==> Creating app bundle at $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/mitm-desktop"
chmod +x "$APP_DIR/Contents/MacOS/mitm-desktop"

SRC_ICON="$ROOT_DIR/mitm-ui/extension/icons/icon-128.png"
if [[ -f "$SRC_ICON" ]] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET_DIR="$(mktemp -d)/AppIcon.iconset"
  mkdir -p "$ICONSET_DIR"
  for size in 16 32 64 128 256 512; do
    sips -z "$size" "$size" "$SRC_ICON" --out "$ICONSET_DIR/icon_${size}x${size}.png" >/dev/null
    size2=$((size * 2))
    sips -z "$size2" "$size2" "$SRC_ICON" --out "$ICONSET_DIR/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET_DIR" -o "$APP_DIR/Contents/Resources/AppIcon.icns"
  rm -rf "$(dirname "$ICONSET_DIR")"
fi

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleExecutable</key>
  <string>mitm-desktop</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_NAME}</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
EOF

if command -v codesign >/dev/null 2>&1; then
  SIGN_IDENTITY="${MACOS_CODESIGN_IDENTITY:-}"
  if [[ -z "$SIGN_IDENTITY" ]]; then
    # Auto-pick a local Apple Development or self-signed "MITM Desktop Local" identity if available.
    SIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | awk -F'"' '/Apple Development|MITM Desktop Local/{print $2; exit}' || true)"
  fi
  if [[ -n "$SIGN_IDENTITY" ]]; then
    echo "==> Signing app bundle with identity: $SIGN_IDENTITY"
    codesign --force --deep --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID" "$APP_DIR"
  else
    echo "==> Applying ad-hoc signature (set MACOS_CODESIGN_IDENTITY to use a stable local cert)..."
    codesign --force --deep --sign - --identifier "$BUNDLE_ID" "$APP_DIR"
  fi
fi

echo "==> Done: $APP_DIR"
echo "    Run:     open \"$APP_DIR\""
echo "    Install: cp -R \"$APP_DIR\" /Applications/"
