#!/bin/sh
# Wrap the release binary in a macOS app bundle so it shows up in
# Applications, Launchpad and Spotlight.
#
#   cargo build --release && scripts/macos-app.sh [OUT_DIR]
#
# Creates OUT_DIR/OpenConnect GUI.app (OUT_DIR defaults to target/release).

set -eu

cd "$(dirname "$0")/.."
OUT_DIR="${1:-target/release}"
BIN="target/release/rust-openconnect-gui"
APP="$OUT_DIR/OpenConnect GUI.app"

[ -f "$BIN" ] || { echo "error: $BIN not found — run 'cargo build --release' first" >&2; exit 1; }
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/rust-openconnect-gui"
cp assets/macos/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
sed "s/@VERSION@/$VERSION/g" assets/macos/Info.plist > "$APP/Contents/Info.plist"

# Ad-hoc signature: not a Developer ID, but Apple Silicon requires every app
# to be signed, and it seals the bundle so macOS treats it as one app.
codesign --force --deep --sign - "$APP"

echo "built $APP (version $VERSION)"
