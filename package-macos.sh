#!/bin/sh
# Builds dist/PeerDesk.app (Apple silicon + Intel) and dist/PeerDesk-macOS.zip.
set -e
cd "$(dirname "$0")"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)

# Older targets make the linker pull Swift overlays (libswiftCoreMedia) that
# macOS 12 lacks; 12.3 is also the first version with ScreenCaptureKit.
export MACOSX_DEPLOYMENT_TARGET=12.3
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin

APP=dist/PeerDesk.app
rm -rf dist
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
lipo -create -output "$APP/Contents/MacOS/PeerDesk" \
  target/aarch64-apple-darwin/release/peerdesk target/x86_64-apple-darwin/release/peerdesk

# Icon from the SVG drawing, rendered at every size macOS asks for.
TMP=$(mktemp -d)
mkdir "$TMP/icon.iconset"
for s in 16 32 128 256 512; do
  cargo run -q --example icon -- assets/appicon.svg "$TMP/icon.iconset/icon_${s}x${s}.png" $s
  cargo run -q --example icon -- assets/appicon.svg "$TMP/icon.iconset/icon_${s}x${s}@2x.png" $((s*2))
done
iconutil -c icns "$TMP/icon.iconset" -o "$APP/Contents/Resources/PeerDesk.icns"
rm -rf "$TMP"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>PeerDesk</string>
  <key>CFBundleDisplayName</key><string>PeerDesk</string>
  <key>CFBundleIdentifier</key><string>app.peerdesk.PeerDesk</string>
  <key>CFBundleExecutable</key><string>PeerDesk</string>
  <key>CFBundleIconFile</key><string>PeerDesk</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.3</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSScreenCaptureUsageDescription</key><string>PeerDesk mostra il tuo schermo solo a chi hai accettato.</string>
</dict></plist>
EOF

# Ad-hoc signature: no Apple developer account, so first launch needs right-click › Apri.
codesign --force --deep --sign - "$APP"
ditto -c -k --keepParent "$APP" dist/PeerDesk-macOS.zip
echo "Ready: dist/PeerDesk-macOS.zip"
