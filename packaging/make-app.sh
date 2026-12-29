#!/bin/bash
# Wrap the release binary in RustyPad.app and sign it.
# With the maintainer's local signing identity (if this Mac has it), macOS keeps the
# Screen Recording and Accessibility grants across rebuilds (designated requirement =
# bundle id + certificate). Anywhere else the app is signed ad hoc, which works the same
# but macOS asks for those permissions again after each rebuild.
# RUSTYPAD_SIGN=adhoc forces the ad hoc signature (used for the public download).
set -euo pipefail
cd "$(dirname "$0")/.."
APP=target/RustyPad.app
KC="$HOME/Library/Keychains/rustypad-signing.keychain-db"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp packaging/Info.plist "$APP/Contents/Info.plist"
cp target/release/rustypad "$APP/Contents/MacOS/rustypad"
# Redraw the icons when they are missing or older than the script that draws them.
if [ ! -f packaging/icon/out/RustyPad.icns ] || [ packaging/icon/make-icons.swift -nt packaging/icon/out/RustyPad.icns ]; then
    swift packaging/icon/make-icons.swift packaging/icon/out
    iconutil -c icns -o packaging/icon/out/RustyPad.icns packaging/icon/out/RustyPad.iconset
fi
mkdir -p "$APP/Contents/Resources"
cp packaging/icon/out/RustyPad.icns "$APP/Contents/Resources/RustyPad.icns"
cp packaging/icon/out/menubar.png packaging/icon/out/menubar@2x.png "$APP/Contents/Resources/"
PASS="$HOME/.config/rustypad/signing-keychain.pass"
if [ "${RUSTYPAD_SIGN:-}" != adhoc ] && [ -f "$KC" ] && [ -f "$PASS" ] && security unlock-keychain -p "$(cat "$PASS")" "$KC" 2>/dev/null \
    && security find-identity -p codesigning "$KC" | grep -q "RustyPad Local Signing"; then
    codesign --force --keychain "$KC" --sign "RustyPad Local Signing" --identifier dev.rustypad.app "$APP"
else
    codesign --force --sign - --identifier dev.rustypad.app "$APP"
    echo "Signed ad hoc: after each rebuild, allow Screen Recording (and Accessibility) for RustyPad again."
fi
codesign -d -r- "$APP" 2>&1 | tail -1
echo "Built $APP"
