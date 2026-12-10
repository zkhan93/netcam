#!/usr/bin/env python3
"""Like netcam-send, but every frame carries the time it was made, in its pixels.

    python3 tools/stamp_sender.py --host 127.0.0.1 --port 5000

Used with tools/latency_probe.py to measure end-to-end latency. The timestamp
is taken immediately before the frame enters the encoder, which stands in for
the moment a real camera hands over a frame.
"""
import argparse
import os
import sys
import threading
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import stamp  # noqa: E402


def background(w, h):
    """I420 frame: horizontal luma gradient, neutral chroma."""
    row = bytes((16 + (x * 219) // max(1, w - 1)) for x in range(w))
    y = bytearray(row * h)
    uv = bytes([128]) * ((w // 2) * (h // 2) * 2)
    return y, uv


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=5000)
    ap.add_argument("--width", type=int, default=1280)
    ap.add_argument("--height", type=int, default=720)
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--quality", type=int, default=85)
    a = ap.parse_args()

    Gst.init(None)
    w, h, fps = a.width, a.height, a.fps
    pipe = Gst.parse_launch(
        f"appsrc name=src is-live=true format=time do-timestamp=true "
        f"caps=video/x-raw,format=I420,width={w},height={h},framerate={fps}/1 "
        f"! jpegenc quality={a.quality} ! rtpjpegpay mtu=1400 "
        f"! udpsink host={a.host} port={a.port} sync=false async=false"
    )
    src = pipe.get_by_name("src")
    y0, uv = background(w, h)
    bar = max(8, w // 40)

    def pump():
        period = 1.0 / fps
        nxt = time.monotonic()
        n = 0
        while True:
            y = bytearray(y0)
            # moving white bar so a human can see the feed is live
            x = (n * bar // 2) % (w - bar)
            for r in range(h // 3, h):
                y[r * w + x:r * w + x + bar] = b"\xeb" * bar
            stamp.stamp_luma(y, w, time.time_ns() // 1000)
            src.emit("push-buffer", Gst.Buffer.new_wrapped(bytes(y) + uv))
            n += 1
            nxt += period
            d = nxt - time.monotonic()
            if d > 0:
                time.sleep(d)
            else:
                nxt = time.monotonic()

    pipe.set_state(Gst.State.PLAYING)
    threading.Thread(target=pump, daemon=True).start()
    print(f"sending {w}x{h}@{fps} stamped RTP/JPEG to {a.host}:{a.port}", flush=True)
    try:
        GLib.MainLoop().run()
    except KeyboardInterrupt:
        pass
    pipe.set_state(Gst.State.NULL)


if __name__ == "__main__":
    main()
