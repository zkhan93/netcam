#!/usr/bin/env bash
# verify-linux.sh: run the whole Linux proof on this machine and print the evidence.
#   stamped test pattern -> RTP/JPEG over UDP -> netcam-recv -> /dev/video10 -> apps
# Needs the loopback device to exist first (README, "Commands you run once").
set -uo pipefail
cd "$(dirname "$0")"
DEV=${1:-/dev/video10}
PORT=${2:-5000}
OUT=${OUT:-$(mktemp -d)}

[ -e "$DEV" ] || { echo "$DEV missing: run the modprobe command from the README first"; exit 1; }

python3 tools/stamp_sender.py --port "$PORT" >"$OUT/sender.log" 2>&1 & S=$!
./netcam-recv "$PORT" "$DEV" >"$OUT/recv.log" 2>&1 & R=$!
trap 'kill $S $R 2>/dev/null' EXIT
sleep 2

echo "== v4l2-ctl --list-devices"
v4l2-ctl --list-devices 2>&1 | sed -n "/netcam/,/^$/p"
echo "== v4l2-ctl --all (format)"
v4l2-ctl -d "$DEV" --all 2>&1 | grep -E "Driver name|Card type|Capabilities|Width/Height|Pixel Format" | head -8

echo "== ffmpeg reads one frame from $DEV (any v4l2 app path)"
ffmpeg -hide_banner -loglevel error -f v4l2 -i "$DEV" -frames:v 1 -update 1 -y "$OUT/from-device.png" \
  && echo "saved $OUT/from-device.png"

echo "== latency: stamp in pixels -> read back from $DEV"
python3 tools/latency_probe.py --device "$DEV" -n 300

echo "== baseline: same stream read straight off the network (no loopback)"
kill $R 2>/dev/null; wait $R 2>/dev/null
python3 tools/latency_probe.py --udp "$PORT" -n 300
echo "logs and frame in $OUT"
