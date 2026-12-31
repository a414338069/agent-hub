#!/usr/bin/env bash
set -euo pipefail

# Build and package Agent Hub for macOS (.app, .dmg, .tar.gz, SHA256SUMS.txt).
# Run this script on macOS with Xcode Command Line Tools and Rust stable installed.

ARCH="native"
OUT_DIR="dist/macos"
VERSION=""
SIGN_IDENTITY="-"
SKIP_DMG=0

usage() {
  cat <<'EOF'
Usage: ./scripts/package-macos.sh [options]

Options:
  --arch <native|arm64|x86_64|universal>  Target architecture (default: native)
  --out-dir <dir>                         Output directory (default: dist/macos)
  --version <ver>                         Override bundle version (default: Cargo.toml version)
  --sign <identity>                       Codesign identity (default: - for ad-hoc)
  --skip-dmg                              Skip creating the .dmg disk image
  -h, --help                              Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      ARCH="${2:?--arch requires a value}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:?--out-dir requires a value}"
      shift 2
      ;;
    --version)
      VERSION="${2:?--version requires a value}"
      shift 2
      ;;
    --sign)
      SIGN_IDENTITY="${2:?--sign requires a value}"
      shift 2
      ;;
    --skip-dmg)
      SKIP_DMG=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: scripts/package-macos.sh must be run on macOS (Darwin)." >&2
  exit 1
fi

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

if [[ -z "$VERSION" ]]; then
  VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)"
fi
if [[ -z "$VERSION" ]]; then
  echo "error: failed to detect version from Cargo.toml" >&2
  exit 1
fi

for cmd in cargo sips iconutil codesign tar shasum; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "error: required tool not found: $cmd" >&2
    exit 1
  fi
done
if [[ "$SKIP_DMG" -eq 0 ]] && ! command -v hdiutil >/dev/null 2>&1; then
  echo "error: required tool not found: hdiutil (pass --skip-dmg to skip DMG generation)" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
OUT_DIR_ABS="$(cd "$OUT_DIR" && pwd)"
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agent-hub-macos-pkg.XXXXXX")"
trap 'rm -rf "$WORK_DIR"' EXIT

TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"

build_target() {
  local triple="$1"
  echo "==> Building agent-hub ($triple)"
  cargo build --release --target "$triple" --bin agent-hub
  echo "==> Building agent-hub-desktop ($triple)"
  cargo build --release --target "$triple" --features desktop --bin agent-hub-desktop
}

case "$ARCH" in
  native)
    HOST_ARCH="$(uname -m)"
    if [[ "$HOST_ARCH" == "arm64" ]]; then
      ARCH_LABEL="arm64"
    else
      ARCH_LABEL="x86_64"
    fi
    echo "==> Building agent-hub (native $ARCH_LABEL)"
    cargo build --release --bin agent-hub
    echo "==> Building agent-hub-desktop (native $ARCH_LABEL)"
    cargo build --release --features desktop --bin agent-hub-desktop
    CLI_BIN="$TARGET_DIR/release/agent-hub"
    DESKTOP_BIN="$TARGET_DIR/release/agent-hub-desktop"
    ;;
  arm64)
    ARCH_LABEL="arm64"
    build_target "aarch64-apple-darwin"
    CLI_BIN="$TARGET_DIR/aarch64-apple-darwin/release/agent-hub"
    DESKTOP_BIN="$TARGET_DIR/aarch64-apple-darwin/release/agent-hub-desktop"
    ;;
  x86_64)
    ARCH_LABEL="x86_64"
    build_target "x86_64-apple-darwin"
    CLI_BIN="$TARGET_DIR/x86_64-apple-darwin/release/agent-hub"
    DESKTOP_BIN="$TARGET_DIR/x86_64-apple-darwin/release/agent-hub-desktop"
    ;;
  universal)
    ARCH_LABEL="universal"
    if ! command -v lipo >/dev/null 2>&1; then
      echo "error: lipo not found (install Xcode Command Line Tools)" >&2
      exit 1
    fi
    build_target "aarch64-apple-darwin"
    build_target "x86_64-apple-darwin"
    CLI_BIN="$WORK_DIR/agent-hub"
    DESKTOP_BIN="$WORK_DIR/agent-hub-desktop"
    lipo -create \
      "$TARGET_DIR/aarch64-apple-darwin/release/agent-hub" \
      "$TARGET_DIR/x86_64-apple-darwin/release/agent-hub" \
      -output "$CLI_BIN"
    lipo -create \
      "$TARGET_DIR/aarch64-apple-darwin/release/agent-hub-desktop" \
      "$TARGET_DIR/x86_64-apple-darwin/release/agent-hub-desktop" \
      -output "$DESKTOP_BIN"
    ;;
  *)
    echo "error: unsupported --arch '$ARCH' (expected native, arm64, x86_64, universal)" >&2
    exit 1
    ;;
esac

ICON_PNG="$REPO_ROOT/assets/agent-hub-1024.png"
if [[ ! -f "$ICON_PNG" ]]; then
  echo "error: missing master PNG icon: $ICON_PNG" >&2
  exit 1
fi

echo "==> Generating AgentHub.icns"
ICONSET_DIR="$WORK_DIR/AgentHub.iconset"
mkdir -p "$ICONSET_DIR"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$ICON_PNG" --out "$ICONSET_DIR/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$ICON_PNG" --out "$ICONSET_DIR/icon_${size}x${size}@2x.png" >/dev/null
done
ICNS_PATH="$WORK_DIR/AgentHub.icns"
iconutil -c icns "$ICONSET_DIR" -o "$ICNS_PATH"

APP_NAME="Agent Hub.app"
APP_DIR="$OUT_DIR_ABS/$APP_NAME"
rm -rf "$APP_DIR"
mkdir -p \
  "$APP_DIR/Contents/MacOS" \
  "$APP_DIR/Contents/Resources/skills/hub-architect" \
  "$APP_DIR/Contents/Resources/skills/hub-tech-lead" \
  "$APP_DIR/Contents/Resources/dsh-hub-bridge/lib" \
  "$APP_DIR/Contents/Resources/pi-hub-bridge/lib" \
  "$APP_DIR/Contents/Resources/codex-hub-bridge/lib" \
  "$APP_DIR/Contents/Resources/claude-hub-bridge/lib"

echo "==> Assembling $APP_DIR"
cp "$DESKTOP_BIN" "$APP_DIR/Contents/MacOS/agent-hub-desktop"
cp "$CLI_BIN" "$APP_DIR/Contents/MacOS/agent-hub"
chmod +x "$APP_DIR/Contents/MacOS/agent-hub-desktop" "$APP_DIR/Contents/MacOS/agent-hub"

cp "$ICNS_PATH" "$APP_DIR/Contents/Resources/AgentHub.icns"
cp "$REPO_ROOT/skills/hub-architect/SKILL.md" "$APP_DIR/Contents/Resources/skills/hub-architect/SKILL.md"
cp "$REPO_ROOT/skills/hub-tech-lead/SKILL.md" "$APP_DIR/Contents/Resources/skills/hub-tech-lead/SKILL.md"

BRIDGE_SRC="$REPO_ROOT/dsh-hub-bridge"
BRIDGE_DST="$APP_DIR/Contents/Resources/dsh-hub-bridge"
for rel in package.json cordis.patch.yml index.js client.js README.md; do
  cp "$BRIDGE_SRC/$rel" "$BRIDGE_DST/$rel"
done
for js_file in "$BRIDGE_SRC"/lib/*.js; do
  cp "$js_file" "$BRIDGE_DST/lib/"
done

# Sanity check: ensure test/ and test-kit/ are never shipped.
if [[ -e "$BRIDGE_DST/test" || -e "$BRIDGE_DST/test-kit" ]]; then
  echo "error: test/ or test-kit/ unexpectedly present in bundle" >&2
  exit 1
fi

PI_BRIDGE_SRC="$REPO_ROOT/pi-hub-bridge"
PI_BRIDGE_DST="$APP_DIR/Contents/Resources/pi-hub-bridge"
for rel in package.json README.md index.js worker.mjs; do
  cp "$PI_BRIDGE_SRC/$rel" "$PI_BRIDGE_DST/$rel"
done
for js_file in "$PI_BRIDGE_SRC"/lib/*.js; do
  cp "$js_file" "$PI_BRIDGE_DST/lib/"
done

# Sanity check: the pure Pi bridge runtime (10 files) ships without tests.
for rel in package.json README.md index.js worker.mjs \
  lib/config.js lib/http.js lib/sse.js lib/messages.js lib/rpc-client.js lib/usage.js; do
  if [[ ! -f "$PI_BRIDGE_DST/$rel" ]]; then
    echo "error: pi-hub-bridge payload is missing $rel" >&2
    exit 1
  fi
done
if [[ -e "$PI_BRIDGE_DST/test" || -e "$PI_BRIDGE_DST/test-kit" ]]; then
  echo "error: pi-hub-bridge test/ or test-kit/ unexpectedly present in bundle" >&2
  exit 1
fi

CODEX_BRIDGE_SRC="$REPO_ROOT/codex-hub-bridge"
CODEX_BRIDGE_DST="$APP_DIR/Contents/Resources/codex-hub-bridge"
for rel in package.json README.md worker.mjs; do
  cp "$CODEX_BRIDGE_SRC/$rel" "$CODEX_BRIDGE_DST/$rel"
done
for js_file in "$CODEX_BRIDGE_SRC"/lib/*.js; do
  cp "$js_file" "$CODEX_BRIDGE_DST/lib/"
done

# Sanity check: the pure Codex bridge runtime (9 files) ships without tests.
for rel in package.json README.md worker.mjs \
  lib/config.js lib/http.js lib/sse.js lib/messages.js lib/codex-runner.js lib/usage.js; do
  if [[ ! -f "$CODEX_BRIDGE_DST/$rel" ]]; then
    echo "error: codex-hub-bridge payload is missing $rel" >&2
    exit 1
  fi
done
if [[ -e "$CODEX_BRIDGE_DST/test" || -e "$CODEX_BRIDGE_DST/test-kit" ]]; then
  echo "error: codex-hub-bridge test/ or test-kit/ unexpectedly present in bundle" >&2
  exit 1
fi

CLAUDE_BRIDGE_SRC="$REPO_ROOT/claude-hub-bridge"
CLAUDE_BRIDGE_DST="$APP_DIR/Contents/Resources/claude-hub-bridge"
for rel in package.json README.md worker.mjs; do
  cp "$CLAUDE_BRIDGE_SRC/$rel" "$CLAUDE_BRIDGE_DST/$rel"
done
for js_file in "$CLAUDE_BRIDGE_SRC"/lib/*.js; do
  cp "$js_file" "$CLAUDE_BRIDGE_DST/lib/"
done

# Sanity check: the pure Claude bridge runtime (9 files) ships without tests.
for rel in package.json README.md worker.mjs \
  lib/config.js lib/http.js lib/sse.js lib/messages.js lib/claude-runner.js lib/usage.js; do
  if [[ ! -f "$CLAUDE_BRIDGE_DST/$rel" ]]; then
    echo "error: claude-hub-bridge payload is missing $rel" >&2
    exit 1
  fi
done
if [[ -e "$CLAUDE_BRIDGE_DST/test" || -e "$CLAUDE_BRIDGE_DST/test-kit" ]]; then
  echo "error: claude-hub-bridge test/ or test-kit/ unexpectedly present in bundle" >&2
  exit 1
fi

cat >"$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>Agent Hub</string>
  <key>CFBundleExecutable</key>
  <string>agent-hub-desktop</string>
  <key>CFBundleIconFile</key>
  <string>AgentHub</string>
  <key>CFBundleIdentifier</key>
  <string>com.agenthub.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Agent Hub</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>LSUIElement</key>
  <false/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

echo "==> Codesigning ($SIGN_IDENTITY)"
codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

TAR_NAME="AgentHub-${VERSION}-macos-${ARCH_LABEL}.tar.gz"
TAR_PATH="$OUT_DIR_ABS/$TAR_NAME"
rm -f "$TAR_PATH"
echo "==> Creating $TAR_NAME"
tar -C "$OUT_DIR_ABS" -czf "$TAR_PATH" "$APP_NAME"

ARTIFACTS=("$TAR_NAME")
if [[ "$SKIP_DMG" -eq 0 ]]; then
  DMG_NAME="AgentHub-${VERSION}-macos-${ARCH_LABEL}.dmg"
  DMG_PATH="$OUT_DIR_ABS/$DMG_NAME"
  DMG_STAGE="$WORK_DIR/dmg-stage"
  mkdir -p "$DMG_STAGE"
  cp -R "$APP_DIR" "$DMG_STAGE/$APP_NAME"
  ln -s /Applications "$DMG_STAGE/Applications"
  rm -f "$DMG_PATH"
  echo "==> Creating $DMG_NAME"
  hdiutil create \
    -volname "Agent Hub" \
    -srcfolder "$DMG_STAGE" \
    -ov \
    -format UDZO \
    "$DMG_PATH"
  ARTIFACTS+=("$DMG_NAME")
fi

echo "==> Writing SHA256SUMS.txt"
(
  cd "$OUT_DIR_ABS"
  shasum -a 256 "${ARTIFACTS[@]}" > SHA256SUMS.txt
)

echo "==> Done! Artifacts in $OUT_DIR_ABS:"
ls -lh "$OUT_DIR_ABS"
cat "$OUT_DIR_ABS/SHA256SUMS.txt"
