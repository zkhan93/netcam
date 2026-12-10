#!/usr/bin/env bash
# Build the Rust core as a universal (arm64 + x86_64) static library for the
# Camera Extension. Run by Xcode before compiling the extension.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=13.0
out=target/universal-apple-darwin/release
mkdir -p "$out"
libs=()
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  rustup target add "$t" >/dev/null 2>&1 || true
  cargo build --release --lib --target "$t"
  libs+=("target/$t/release/libnetcam.a")
done
lipo -create "${libs[@]}" -output "$out/libnetcam.a"
echo "built $out/libnetcam.a"
