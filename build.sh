#!/usr/bin/env bash
# Build MelioraWisper as one runnable artifact.
#   ./build.sh                    this machine's platform
#   ./build.sh --mac              dist/MelioraWisper.app  (macOS host only)
#   ./build.sh --windows          dist/MelioraWisper.exe  (Windows host only)
#   ./build.sh --mac --universal  one .app for arm64 + x86_64
#   ./build.sh --debug            a debug build, same artifact names
#   ./build.sh --dry-run          print every step, run nothing
set -euo pipefail
cd "$(dirname "$0")"

usage() {
  cat <<'EOF'
Build MelioraWisper as one runnable artifact.

  ./build.sh                    this machine's platform
  ./build.sh --mac              dist/MelioraWisper.app  (macOS host only)
  ./build.sh --windows          dist/MelioraWisper.exe  (Windows host only)
  ./build.sh --mac --universal  one .app for arm64 + x86_64
  ./build.sh --debug            a debug build, same artifact names
  ./build.sh --dry-run          print every step, run nothing
  ./build.sh --help             this text
EOF
}

TARGET=""
UNIVERSAL=0
DEBUG=0
DRY=0

while [ $# -gt 0 ]; do
  case "$1" in
    --mac|--macos) TARGET=mac ;;
    --windows|--win|--exe) TARGET=windows ;;
    --universal) UNIVERSAL=1 ;;
    --debug) DEBUG=1 ;;
    --dry-run) DRY=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "build.sh: unknown argument '$1'" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

case "$(uname -s)" in
  Darwin) HOST=mac ;;
  MINGW*|MSYS*|CYGWIN*) HOST=windows ;;
  *) HOST=other ;;
esac

[ -n "$TARGET" ] || TARGET="$HOST"

if [ "$TARGET" != "$HOST" ]; then
  echo "build.sh: cross-host builds are not supported; build each on its own host." >&2
  exit 2
fi

if [ "$TARGET" = other ]; then
  echo "build.sh: this host is neither macOS nor Windows; run 'cargo build --release'." >&2
  exit 2
fi

need() { command -v "$1" >/dev/null 2>&1 || { echo "build.sh: missing '$1'." >&2; exit 1; }; }
run() {
  if [ "$DRY" = 1 ]; then printf '  +'; printf ' %q' "$@"; echo
  else "$@"; fi
}

need cargo

PRODUCT="MelioraWisper"
VERSION="$(grep '^version' Cargo.toml | head -1 | cut -d'"' -f2)"
PROFILE=release
[ "$DEBUG" = 1 ] && PROFILE=debug

mkdir -p dist

if [ "$TARGET" = mac ]; then
  if [ "$UNIVERSAL" = 1 ]; then
    for triple in aarch64-apple-darwin x86_64-apple-darwin; do
      echo "==> cargo build --$PROFILE --target $triple"
      if [ "$DEBUG" = 1 ]; then run cargo build --target "$triple"
      else run cargo build --release --target "$triple"; fi
    done
    echo "==> lipo the two architectures"
    run lipo -create "target/aarch64-apple-darwin/$PROFILE/meliora-wisper" "target/x86_64-apple-darwin/$PROFILE/meliora-wisper" -output "target/universal-meliora-wisper"
    BINARY="target/universal-meliora-wisper"
  else
    if [ "$DEBUG" = 1 ]; then run cargo build; else run cargo build --release; fi
    BINARY="target/$PROFILE/meliora-wisper"
  fi

  APP="dist/$PRODUCT.app"
  echo "==> assembling $APP"
  if [ "$DRY" = 1 ]; then echo "  + rm -rf $APP"; else rm -rf "$APP"; fi
  run mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
  run cp "$BINARY" "$APP/Contents/MacOS/meliora-wisper"
  # The Dock and Finder icon. Without this the bundle had the generic app
  # icon: Tauri's bundler is off (`bundle.active` is false), so nothing else
  # copies the icon into the hand-assembled .app.
  run cp icons/icon.icns "$APP/Contents/Resources/AppIcon.icns"

  PLIST="$APP/Contents/Info.plist"
  if [ "$DRY" = 1 ]; then echo "  + write $PLIST"
  else
    cat > "$PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$PRODUCT</string>
  <key>CFBundleDisplayName</key><string>$PRODUCT</string>
  <key>CFBundleIdentifier</key><string>com.unravlerstudio.meliora.wisper</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>meliora-wisper</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSUIElement</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>MelioraWisper borrows Meliora Desktop's microphone to dictate into any app.</string>
</dict>
</plist>
PLIST
  fi

  if command -v codesign >/dev/null 2>&1; then
    echo "==> ad-hoc signing"
    run codesign --force --deep --sign - "$APP"
  fi
  if [ "$DRY" = 1 ]; then echo "==> dry run: no artifact was produced"; exit 0; fi
  echo "==> $APP"
else
  if [ "$DEBUG" = 1 ]; then run cargo build; else run cargo build --release; fi
  EXE="target/$PROFILE/meliora-wisper.exe"
  if [ "$DRY" = 1 ]; then echo "  + cp $EXE dist/$PRODUCT.exe"; echo "==> dry run: no artifact was produced"; exit 0; fi
  [ -f "$EXE" ] || { echo "build.sh: cargo finished but $EXE is not there." >&2; exit 1; }
  cp "$EXE" "dist/$PRODUCT.exe"
  echo "==> dist/$PRODUCT.exe"
fi
