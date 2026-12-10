#!/usr/bin/env python3
"""Read stamped frames the way an app would and report how old each one is.

    # from the loopback webcam (what Zoom/Chrome/ffplay read):
    python3 tools/latency_probe.py --device /dev/video10 -n 300
    # straight from the network, no loopback (isolates network + decode):
    python3 tools/latency_probe.py --udp 5000 -n 300

Age = time the frame was read here - time stamped into its pixels by
tools/stamp_sender.py. Sender and probe must share a clock: same machine, or
two machines synced with chrony/PTP (then the sync error adds to the result).
"""
import argparse
import os
import statistics
import sys
import time

import gi

gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst  # noqa: E402

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import stamp  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--device")
    g.add_argument("--udp", type=int)
    ap.add_argument("--size", default="1280x720", help="loopback frame size (must match the writer)")
    ap.add_argument("-n", type=int, default=300, help="frames to measure")
    ap.add_argument("--skip", type=int, default=30, help="warm-up frames to ignore")
    a = ap.parse_args()

    Gst.init(None)
    if a.device:
        # Ask for exactly what netcam-recv writes; otherwise v4l2src tries to
        # set its own format on the loopback and gets EBUSY.
        w, h = a.size.split("x")
        head = f"v4l2src device={a.device} ! video/x-raw,format=YUY2,width={w},height={h}"
    else:
        head = (f"udpsrc port={a.udp} buffer-size=4194304 caps=application/x-rtp,media=video,"
                f"encoding-name=JPEG,payload=26,clock-rate=90000 ! rtpjpegdepay ! jpegdec")
    pipe = Gst.parse_launch(
        f"{head} ! videoconvert ! video/x-raw,format=GRAY8 "
        f"! appsink name=sink emit-signals=true sync=false max-buffers=1 drop=true"
    )
    sink = pipe.get_by_name("sink")
    loop = GLib.MainLoop()
    ages, bad, seen = [], 0, 0

    def on_sample(s):
        nonlocal bad, seen
        now = time.time_ns() // 1000
        smp = s.emit("pull-sample")
        st = smp.get_caps().get_structure(0)
        w = st.get_value("width")
        buf = smp.get_buffer()
        ok, m = buf.map(Gst.MapFlags.READ)
        try:
            stride = len(m.data) // st.get_value("height")
            ts = stamp.read_luma(m.data, w, stride)
        finally:
            buf.unmap(m)
        seen += 1
        if seen <= a.skip:
            return Gst.FlowReturn.OK
        if ts is None:
            bad += 1
        else:
            ages.append(stamp.age_us(ts, now) / 1000.0)
        if len(ages) + bad >= a.n:
            GLib.idle_add(loop.quit)
        return Gst.FlowReturn.OK

    sink.connect("new-sample", on_sample)
    bus = pipe.get_bus()
    bus.add_signal_watch()
    bus.connect("message::error", lambda b, m: (print(m.parse_error(), file=sys.stderr), loop.quit()))
    pipe.set_state(Gst.State.PLAYING)
    GLib.timeout_add_seconds(60, loop.quit)
    loop.run()
    pipe.set_state(Gst.State.NULL)

    src = a.device or f"udp:{a.udp}"
    if not ages:
        print(f"{src}: no readable stamps ({bad} unreadable)")
        sys.exit(1)
    q = statistics.quantiles(ages, n=20)
    print(f"{src}: {len(ages)} frames, {bad} unreadable | latency ms: "
          f"min {min(ages):.1f}  median {statistics.median(ages):.1f}  "
          f"mean {statistics.mean(ages):.1f}  p95 {q[18]:.1f}  max {max(ages):.1f}")


if __name__ == "__main__":
    main()
