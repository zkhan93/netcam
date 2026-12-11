#!/usr/bin/env bash
# Run on your laptop: build netcam for the Pi, copy it there, install the service.
#   packaging/pi/deploy.sh [ssh-host]        (default: pi-bot)
# You'll be asked for the Pi's sudo password once.
set -euo pipefail
host=${1:-pi-bot}
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
arch=$(ssh "$host" uname -m)
case "$arch" in
  aarch64) target=aarch64-unknown-linux-musl ;;
  armv7l)  target=armv7-unknown-linux-musleabihf ;;
  x86_64)  target=x86_64-unknown-linux-musl ;;
  *) echo "unsupported architecture on $host: $arch" >&2; exit 1 ;;
esac
rustup target add "$target" >/dev/null
# Static binary, linked with Rust's own linker: no cross C toolchain needed.
# --no-default-features: the Pi encodes in hardware and needs no C++ OpenH264.
RUSTFLAGS="-C linker=rust-lld -C link-self-contained=yes" cargo build --release --no-default-features --target "$target"
ssh "$host" mkdir -p netcam
scp -q "target/$target/release/netcam" packaging/pi/netcam-send.service packaging/pi/install.sh "$host":netcam/
ssh -t "$host" sudo netcam/install.sh
