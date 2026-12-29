#!/bin/bash
# Build the public download: target/dist/RustyPad-<version>-macos-arm64.zip (+ .sha256).
# Signed ad hoc (no Apple Developer ID yet), so on first launch macOS asks the user to
# confirm it in System Settings > Privacy & Security > Open Anyway.
# Build paths are rewritten so no local folder or user names end up in the binary.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname -m)" = arm64 ] || { echo "build the release on an Apple silicon Mac" >&2; exit 1; }
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
[ -n "$VERSION" ] || { echo "no version in Cargo.toml" >&2; exit 1; }
ROOT=$(pwd)
export RUSTFLAGS="--remap-path-prefix=$HOME/.cargo/registry/src=/cargo --remap-path-prefix=$HOME/.cargo/git=/cargo-git --remap-path-prefix=$ROOT=/rustypad --remap-path-prefix=$HOME=/build"
export CFLAGS="-ffile-prefix-map=$ROOT=/rustypad -ffile-prefix-map=$HOME=/build"
cargo build --release --locked
RUSTYPAD_SIGN=adhoc packaging/make-app.sh
BIN=target/RustyPad.app/Contents/MacOS/rustypad
if strings -a "$BIN" | grep -q -F "$HOME"; then
    echo "the binary still contains $HOME; not packaging it:" >&2
    strings -a "$BIN" | grep -F "$HOME" | sort -u | head -5 >&2
    exit 1
fi
OUT=target/dist
rm -rf "$OUT"
mkdir -p "$OUT"
NAME="RustyPad-$VERSION-macos-arm64.zip"
ditto -c -k --keepParent target/RustyPad.app "$OUT/$NAME"
(cd "$OUT" && shasum -a 256 "$NAME" > "$NAME.sha256" && cat "$NAME.sha256")
