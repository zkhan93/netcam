#!/usr/bin/env bash
# Run on your laptop: get netcam onto the camera computer, install the service.
#   packaging/pi/deploy.sh [ssh-host]        (default: pi5)
# You'll be asked for the Pi's sudo password once.
#
# - Pi 4 (hardware H.264 encoder, /dev/video11): a static binary is built
#   here and copied over; it encodes in hardware and needs no OpenH264.
# - Anything else (Pi 5 has no H.264 encoder): the Pi builds netcam itself
#   from GitHub (needs rustup there) with the OpenH264 software encoder.
#   Push your commits first: the Pi builds what is on GitHub's main.
set -euo pipefail
host=${1:-pi5}
repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
ssh -n "$host" mkdir -p netcam
if ssh -n "$host" 'grep -qx bcm2835-codec-encode /sys/class/video4linux/video*/name 2>/dev/null'; then
  arch=$(ssh -n "$host" uname -m)
  case "$arch" in
    aarch64) target=aarch64-unknown-linux-musl ;;
    armv7l)  target=armv7-unknown-linux-musleabihf ;;
    *) echo "unsupported architecture on $host: $arch" >&2; exit 1 ;;
  esac
  rustup target add "$target" >/dev/null
  # Static binary, linked with Rust's own linker: no cross C toolchain needed.
  RUSTFLAGS="-C linker=rust-lld -C link-self-contained=yes" cargo build --release --no-default-features --target "$target"
  scp -q "target/$target/release/netcam" "$host":netcam/
else
  # read-only HTTPS clone: the Pi needs no GitHub key
  url=$(git remote get-url origin | sed "s#^git@github.com:#https://github.com/#")
  ssh -n "$host" "set -e; export PATH=\$HOME/.cargo/bin:\$PATH
    command -v cargo >/dev/null || { echo 'install Rust on $host first: https://rustup.rs' >&2; exit 1; }
    [ -d netcam-src/.git ] || git clone -q '$url' netcam-src
    cd netcam-src && git pull -q --ff-only && git log --oneline -1
    cargo build --release 2>&1 | grep -E '^(error|warning: unused)|Finished' || true
    cp target/release/netcam ~/netcam/netcam"
fi
scp -q packaging/pi/netcam-send.service packaging/pi/install.sh "$host":netcam/
ssh -t "$host" sudo netcam/install.sh
