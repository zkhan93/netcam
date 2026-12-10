#!/usr/bin/env bash
# Build the C API test against libnetcam.a and run it with a local test sender.
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo build -q --release
out=$(mktemp -d)
cc -O2 -Iinclude tests/c/ffi_test.c target/release/libnetcam.a -lpthread -ldl -lm -o "$out/ffi_test"
./target/release/netcam send --source test --size 640x360 --control-port 5021 2>/dev/null & s=$!
trap 'kill $s 2>/dev/null' EXIT
"$out/ffi_test"
