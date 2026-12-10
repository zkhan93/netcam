# netcam

Share one camera over the network so every other computer sees it as a webcam
that is plugged straight in. Any app can then use it: browser calls, Zoom, OBS,
`ffplay`.

The plan: a USB webcam (Logitech HD 1080p) on the Raspberry Pi `pi-bot` sends
its picture as a plain IP stream. Each receiving computer turns that stream into
a virtual webcam. The stream is ordinary UDP, so it works the same over home
Wi-Fi, Ethernet, or a later Wi-Fi Direct link.

**Direction:** one repo and one program, `netcam`, with a native camera on
every OS. The shared core (network receive, RTP/JPEG reassembly, JPEG decode,
"no signal" card) is portable Rust. Only a small backend per OS is native:
v4l2loopback on Linux (done), a CoreMediaIO Camera Extension on macOS
(planned), and MFCreateVirtualCamera on Windows (optional). See "Prior art"
below for why we build rather than reuse.

**Status (2026-12-10):** the Linux receiver is written in Rust (`netcam recv`)
and passes end-to-end tests. The Linux proof works. A test pattern sent over the
network shows up as a webcam called `netcam` on this laptop. `v4l2-ctl`,
`ffmpeg`/`ffplay`, headless Chrome, and the user's own desktop Chrome (through
PipeWire) all see it and play it. It adds about
5 ms on one machine and an estimated ~12 ms Pi→laptop over Wi-Fi. macOS is
researched and planned below, not built. The real Logitech camera is not wired in
yet.

## netcam (Rust): the receiver

```bash
cargo build --release
./target/release/netcam recv                      # 0.0.0.0:5000 -> /dev/video10, 1280x720 @ 30
./target/release/netcam recv --size 1920x1080 -v  # other size, with stats every 10 s
```

What it does, and why it matters for a native feel:
- **The camera is always there.** It opens `/dev/video10` at start and writes a
  "NETCAM / NO SIGNAL" card at the camera's frame rate whenever no stream is
  arriving. So the device is always a capture camera, PipeWire and Chrome list
  it, and apps never see it freeze or vanish when the Pi reboots. Without this
  we had to restart PipeWire and Chrome, as the gotchas below describe.
- **Fixed format:** YUYV, BT.601 limited range, at the size and fps you
  configure. Incoming frames of any size are scaled to it (tested: 1920×1080 from
  the Pi into 1280×720).
- **Own RTP/JPEG depacketizer** (RFC 2435, `src/rtpjpeg.rs`): it handles
  GStreamer senders (two tables, Q=255), ffmpeg senders (one shared table, which
  GStreamer's own depayloader mis-decodes; tested clean here) and Q<128 senders.
  It drops a frame on any lost packet.
- **Follows one sender at a time.** Another can take over once the first has
  been silent for `--idle-ms`.
- Decode uses `zune-jpeg` (pure Rust). The RGB→YUYV conversion is split across
  up to 4 cores. Per 720p frame: decode 2.4 ms, convert 1.3 ms, write 0.2 ms.
  1080p decode takes 6.7 ms.
- Code layout: `src/rtp.rs`, `src/rtpjpeg.rs` and `src/jpeg_tables.rs` handle
  the network; `src/frame.rs` the pixels; `src/recv.rs` the loop;
  `src/camera/linux.rs` the v4l2loopback output via raw V4L2 ioctls. Run
  `cargo test` for 15 unit tests.

### Install as a boot-time service (Linux)

```bash
cargo build --release && sudo packaging/linux/install.sh
```

This installs `/usr/local/bin/netcam`, the modprobe options
(`/etc/modprobe.d/netcam.conf` and `/etc/modules-load.d/netcam.conf`), and a
system unit `netcam.service`. The unit runs as an unprivileged dynamic user in
the `video` group, may touch only `/dev/video10`, starts before the display
manager, and restarts on failure. Uninstall with
`sudo packaging/linux/install.sh --uninstall`.

Installed on this laptop on 2026-12-10. With no stream running, the service
holds `/dev/video10` as a *Video Capture* device and PipeWire lists `netcam
(V4L2)` as a source. A stamped stream sent to it measured 6.6 ms median
(p95 7.8 ms, 300 frames, 0 dropped) from the moment a frame is stamped to the
moment an app reads it from `/dev/video10`. The service went back to "no
signal" when the stream stopped. Not yet checked: that after a reboot, Chrome
lists the camera with no restarts.

## How it works

```
sender                          network               receiver (Linux)
test pattern / USB camera  ──►  RTP/JPEG over UDP  ──► netcam-recv ──► /dev/video10 "netcam" ──► any app
(JPEG frames)                   (port 5000)            depay+decode    v4l2loopback (YUY2 1280x720)
```

- **Format: MJPEG over RTP (RFC 2435) over UDP.** The Logitech outputs MJPEG
  itself, so the Pi can forward the camera's own JPEGs without re-encoding (no CPU
  cost, no extra delay). Every frame stands alone, so a lost packet costs one frame
  and never smears into later frames the way H.264 errors can.
- **Virtual webcam on Linux:** the `v4l2loopback` kernel module creates
  `/dev/video10`. `netcam-recv` writes decoded frames into it, and apps read it
  like any USB webcam. `exclusive_caps=1` makes it look like a capture-only
  device, which Chrome and WebRTC need before they will list it.

## Files

| File | What it is |
|---|---|
| `src/`, `Cargo.toml` | The `netcam` program (Rust). See above. |
| `packaging/linux/` | `install.sh`, systemd unit, modprobe config. |
| `netcam-send` | Sends a live SMPTE test pattern with a clock as RTP/JPEG to `HOST:PORT` (GStreamer). |
| `netcam-recv` | The original GStreamer proof receiver, kept for comparison. Receives RTP/JPEG on `PORT`, decodes it, and writes YUY2 into the loopback device. It can also show the stream in a `window` or decode it to `null` for debugging. |
| `verify-linux.sh` | Runs the whole Linux proof and prints the evidence: device listing, format, a frame read with ffmpeg, and latency through the loopback and straight off the network. |
| `tools/stamp_sender.py` | Sender that writes the current time (µs) into each frame's pixels as 64 black/white squares, for latency measurement. |
| `tools/latency_probe.py` | Reads frames the way an app does (from `/dev/video10`, or straight from UDP), decodes the time in the pixels, and reports how old each frame is. |
| `tools/stamp.py` | Encodes and decodes that time stamp. It survives JPEG: 16 px squares on JPEG's 8×8 grid, plus a 16-bit check word. |
| `tools/webcam-test.html` | Browser `getUserMedia` test: lists cameras, opens the one named `netcam` (or the one picked in the dropdown), and counts frames. **Serve it over http://localhost, not file://** (see the gotchas). `…#auto` runs it without a click. |

## Commands you run once (Linux receiver, needs sudo)

On Ubuntu with kernel 7.0, `v4l2loopback` is already in the kernel package
(`linux-main-modules-v4l2loopback-$(uname -r)`), and Secure Boot is off on this
laptop. So you need no `v4l2loopback-dkms` and no module signing. If Secure Boot
is on and you use the DKMS package instead, enroll the DKMS MOK key when it asks
(`sudo mokutil --import /var/lib/dkms/mok.pub` and reboot).

```bash
sudo apt install -y v4l-utils
```

```bash
sudo modprobe v4l2loopback devices=1 video_nr=10 card_label=netcam exclusive_caps=1 max_buffers=2
```

To check it: `cat /sys/devices/virtual/video4linux/video10/name` prints `netcam`.
To reload with new options: `sudo modprobe -r v4l2loopback`, then the `modprobe`
line again. On the first try here the device came up as "Dummy video device" with
`exclusive_caps=N`, so the options had not been applied. After a reload it was
right.

To make it load at every boot:

```bash
echo v4l2loopback | sudo tee /etc/modules-load.d/netcam.conf
```

```bash
echo 'options v4l2loopback devices=1 video_nr=10 card_label=netcam exclusive_caps=1 max_buffers=2' | sudo tee /etc/modprobe.d/netcam.conf
```

## Run it

```bash
./netcam-send 127.0.0.1 5000          # on the sender (or: the receiver's IP)
```

```bash
./netcam-recv 5000 /dev/video10       # on the receiver
```

Then open the `netcam` camera in any app: `ffplay /dev/video10`, Cheese, or a
browser call. To run the whole check: `./verify-linux.sh`.

Browser test page:

```bash
cd tools && python3 -m http.server 8765 --bind 127.0.0.1
```

Then open http://localhost:8765/webcam-test.html in Chrome. **Start
`netcam-recv` before the browser looks for cameras.** See the Chrome gotchas
below.

## What was proven (Linux, this laptop, 2026-12-10)

Ubuntu, kernel 7.0.0-44, GStreamer 1.28.2, v4l2loopback 0.15.3. The sender and
receiver ran on the same laptop over 127.0.0.1, except for the Pi tests.

- `v4l2-ctl --list-devices` shows `netcam (platform:v4l2loopback-010): /dev/video10`.
  `v4l2-ctl --all` shows `Card type: netcam`, YUYV 1280/720.
- `ffmpeg -f v4l2 -i /dev/video10` reads frames, and they are the network frames
  (checked by eye on a saved frame). `ffplay /dev/video10` opens it as
  `video4linux2 … yuyv422, 1280x720, 30 fps` and plays.
- **Chrome `getUserMedia`** (headless `google-chrome` with
  `--use-fake-ui-for-media-stream`, `tools/webcam-test.html#auto`) listed the
  cameras `Integrated Webcam` and `netcam`, opened `"netcam" 1280x720 @ 30 fps`,
  and rendered 90 frames in 3 s.
- **The user's own desktop Chrome 158** (Wayland; it gets cameras through
  PipeWire) listed `netcam` in its permission popup and played the test pattern
  in `tools/webcam-test.html` served from `http://localhost:8765`. It took the
  three fixes in the next section.
- Not tried: Cheese (not installed) and Zoom.
- **Pi → laptop:** `ffmpeg` on pi-bot sent a 1280×720@30 `testsrc2` as
  RTP/JPEG over home Wi-Fi, and the laptop's GStreamer receiver got 150 clean
  frames (checked on a saved frame). No camera on the Pi was touched.

### Latency

**Method.** `tools/stamp_sender.py` writes `time.time_ns()` into each frame's
pixels just before the JPEG encoder. That stands in for the moment a camera hands
over a frame. `tools/latency_probe.py` reads frames as an app would and subtracts
that stamp from its own clock when the frame arrives. Sender and probe share one
clock (same machine), so no clock sync is needed. Each run measures 300 frames
after 30 warm-up frames, at 1280×720, 30 fps, JPEG quality 85. No stamps were
unreadable.

| Path | median | mean | p95 | max |
|---|---|---|---|---|
| encode → UDP (localhost) → decode, read straight off the network | 3.9 ms | 4.1 ms | 5.3 ms | 10.5 ms |
| same + write into `/dev/video10` + app reads it via `v4l2src` | **5.0 ms** | 5.1 ms | 6.1 ms | 13.8 ms |
| encode → laptop → **Wi-Fi** → Pi (`socat` UDP relay) → **Wi-Fi** → laptop → decode | 17.9 ms | 21.9 ms | 28.1 ms | 273 ms (one spike) |

What this means:
- The software path (encode, packetize, decode, loopback) costs about 5 ms. The
  loopback itself adds about 1 ms over decoding the network stream directly.
- Each Wi-Fi leg added about 7 ms for these ~33 KB frames: (17.9 − 3.9) / 2. So
  **Pi → laptop → app should be about 12 ms plus the camera's own delay.** Expect
  occasional spikes to a few hundred ms on busy Wi-Fi. The round trip was used
  because the Pi and laptop clocks are only NTP-synced (several ms apart), too
  coarse for a one-way measurement.
- Not measured: the camera's own capture delay (USB webcams usually add 1–2
  frames, 33–66 ms) and the app's display delay. For glass-to-glass, point the
  real camera at a phone stopwatch and photograph the stopwatch next to the
  screen.

Bandwidth at 1280×720@30, quality 85: the test-pattern stream is about 86 KB per
frame (~21 Mbit/s), and the stamp pattern is about 33 KB per frame (~8 Mbit/s).
A real camera's MJPEG at 1080p is typically 100–300 KB per frame
(25–70 Mbit/s).

### Latency of the Rust receiver against the GStreamer one

The same stamped sender and the same probe reading `/dev/video10`, alternating
runs of 300 frames each, later the same day:

| Receiver | median (two runs) | p95 |
|---|---|---|
| `netcam-recv` (GStreamer, libjpeg-turbo) | 12.5 / 11.8 ms | 14.4 / 13.0 ms |
| `netcam recv` (Rust) | 13.7 / 11.0 ms | 16.2 / 15.7 ms |

The two are equal within noise. The whole machine was slower than in the
morning table above: the network-only baseline was 9.9 ms against 3.9 ms, with
the same code. Compare rows within one table, not across tables. Before the
conversion was multithreaded, the Rust receiver was about 5.7 ms slower.

### Gotchas found: getting desktop Chrome to see the camera

Headless Chrome reads V4L2 directly and saw `netcam` at once. The user's
desktop Chrome did not, at first. Three separate causes:

1. **Nothing was writing to the device.** With `exclusive_caps=1`, `/dev/video10`
   only reports *Video Capture* while a writer (`netcam-recv`) has it open. The
   rest of the time it looks like an output device, and camera lists skip it.
2. **PipeWire had cached it as "not a camera".** WirePlumber probed the device
   when no writer was attached. `wpctl status` showed `netcam` under *Devices*
   but not under *Sources*, and it does not re-probe when a writer attaches
   (`exclusive_caps` sends no udev event). Fix: with the stream running, run
   `systemctl --user restart wireplumber`. After that, `netcam (V4L2)` appeared
   under Sources and stayed there across a writer restart. Chrome had been
   running since before the device existed, so it also needed a full restart
   (`chrome://restart`). Then its popup listed `netcam`.
3. **A `file://` page gets an anonymised camera list.** From `file://`, even
   after the user allowed the camera, `enumerateDevices()` returned a single
   camera with an empty label and an empty ID. Opening that ID failed with
   `OverconstrainedError`. Serving the same page from `http://localhost` fixed
   it.

For a real install: start the writer (with a "no signal" frame) at boot from a
systemd unit, before the desktop session and PipeWire start. Then the device is
a camera from the moment anything looks for it. **`netcam recv` and
`packaging/linux/` now do exactly this.**

### Gotcha found: ffmpeg's MJPEG → GStreamer RTP depay

By default ffmpeg's `mjpeg` encoder writes **one** quantization table that luma
and chroma share. GStreamer's `rtpjpegdepay` decodes such RTP/JPEG with
corrupted, blocky colour. ffmpeg→ffmpeg and GStreamer→ffmpeg were both fine, and
the fault showed up the same on localhost, so it is not Wi-Fi loss. The fix on
the ffmpeg side is `-huffman default` plus an explicit
`-chroma_intra_matrix <64 values>`. That forces a second table. A real UVC
camera's JPEGs normally carry two tables already, but check this when the
Logitech is wired in. Working ffmpeg sender:

```bash
CQ=17,18,24,47,99,99,99,99,18,21,26,66,99,99,99,99,24,26,56,99,99,99,99,99,47,66,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99
ffmpeg -re -f lavfi -i testsrc2=size=1280x720:rate=30 -c:v mjpeg -huffman default -pix_fmt yuvj420p -q:v 5 -chroma_intra_matrix $CQ -f rtp "rtp://RECEIVER_IP:5000?pkt_size=1400"
```

### What a real Linux receiver program would need (beyond `gst-launch`)

- **Never stop producing frames.** With `exclusive_caps=1` the device stops
  looking like a camera when the writer closes, and apps drop a camera that
  freezes. Keep the loopback open, and when the stream stops, repeat the last
  frame or show a "no signal" card at the same size.
- **Fixed output format:** always write the same size and format (YUY2 1280×720 or
  1920×1080), whatever the sender does, scaling if needed. Then apps that already
  opened the camera keep working.
- **Recover on its own** when the sender restarts. It can start before the sender
  is up. Run it as a systemd user service.
- **Discovery:** announce senders with mDNS (`_netcam._udp`) instead of
  hard-coding IPs.
- **CPU:** hardware JPEG decode (`vajpegdec`), or write MJPEG straight into the
  loopback, since v4l2loopback accepts `MJPG` and browsers decode MJPEG cameras.
  Test that with each app first.
- **Loss:** `rtpjpegdepay` drops any frame with a missing packet. That is fine on
  a LAN. On a lossy link, add a small `rtpjitterbuffer latency=20` for
  reordering, or FEC (`rtpulpfecenc`/`rtpulpfecdec`).

## macOS: plan (not built; this session ran on Linux)

### The proper route: a CoreMediaIO Camera Extension

Since macOS 12.3, virtual cameras are **Camera Extensions**
(`CMIOExtension`). OBS's virtual camera on macOS 13+ is one. Every app that uses
AVFoundation (FaceTime, Zoom, Chrome, Safari, Teams, QuickTime, Photo Booth)
lists the camera with no app-side changes. The older DAL plug-ins (`.plugin` in
`/Library/CoreMediaIO/Plug-Ins/DAL`) were deprecated in 12.3. Recent macOS no
longer loads them, so don't build on them.

The pieces (pattern from Apple's "Create camera extensions with Core Media IO"
sample, WWDC22, and OBS's `mac-virtualcam`):

1. **Host app** (`Netcam.app`): an ordinary app with the camera extension
   embedded at `Contents/Library/SystemExtensions/<id>.systemextension`. It calls
   `OSSystemExtensionRequest.activationRequest` once to install it. The host app
   must live in `/Applications`.
2. **Camera extension:** a `CMIOExtensionProvider` with one
   `CMIOExtensionDevice` ("netcam") and one **source** stream that apps read.
   Following OBS, add a **sink** stream that another process can push frames
   into. The extension runs sandboxed as a system user, so either:
   - (a) the extension receives the UDP/RTP stream itself
     (`com.apple.security.network.client`/`.server` in its sandbox) and decodes
     the JPEGs with VideoToolbox / ImageIO into `CVPixelBuffer`s (`420v` or
     `BGRA`). This is simplest, with no second process. Or
   - (b) the host app (or a small background agent) receives and decodes, and
     pushes `CMSampleBuffer`s into the sink stream through the CoreMediaIO C API
     (`CMIODeviceStartStream` + `CMSimpleQueue`). OBS does this.
3. **Keep frames flowing** with a "no signal" frame when the network is quiet, as
   on Linux.

What it needs:
- **A paid Apple Developer Program membership** ($99/yr). The
  `com.apple.developer.system-extension.install` entitlement and the app-group
  entitlement (whose ID must prefix the extension's Mach service name) need a real
  Team ID. A free account will not do.
- **Signing:** Xcode signs both targets with the same team. To run it on Macs
  other than the build machine, sign with **Developer ID** and **notarize**.
  During development, `systemextensionsctl developer on` relaxes the
  `/Applications` rule, but it needs SIP partly disabled, so avoid it and just
  copy the app into `/Applications`.
- **User approval:** on first activation macOS asks the user to allow it in
  System Settings (Privacy & Security, or *General → Login Items & Extensions →
  Camera Extensions* on macOS 13+). Apps then ask for normal camera permission
  as usual.
- Estimated size: a few hundred lines of Swift (provider, device, stream, RTP/JPEG
  receive and reassembly, decode).

### Shortcut for a first Mac proof: OBS's virtual camera

There is no code to write and no Apple account needed, because OBS's extension is
already signed:

1. Install OBS Studio (28+) on the Mac. Point the sender at the Mac's IP.
2. Add a **Media Source**, untick "Local File", and set the input to the stream.
   - Plain RTP needs an SDP file. Save the following as `netcam.sdp` and use it as
     the input:
     ```
     v=0
     o=- 0 0 IN IP4 0.0.0.0
     s=netcam
     c=IN IP4 0.0.0.0
     t=0 0
     m=video 5000 RTP/AVP 26
     ```
     ffmpeg (which OBS's Media Source uses) may also need
     `protocol_whitelist=file,udp,rtp` in the source's FFmpeg options.
   - If OBS will not open the SDP, have the sender use MPEG-TS over UDP, and set
     the input to `udp://@:5000`. Re-encode to H.264
     (`x264enc tune=zerolatency` or the Pi's `v4l2h264enc`), because MJPEG in
     MPEG-TS is non-standard.
3. Click **Start Virtual Camera**. "OBS Virtual Camera" then shows up in FaceTime,
   Zoom and browsers.

Expect OBS to add a frame or two of delay (its media-source buffering and render
loop). It proves the path, but it is not the final product. None of the Mac steps
have been tried yet.

## Pi side: sending the real Logitech camera (next step)

- The Logitech HD 1080p (C9xx/C270 family) is a standard UVC camera with native
  **MJPEG** at 640×480 up to 1920×1080, 30 fps. So the Pi only forwards JPEGs: no
  decode, no re-encode, near-zero CPU on the Pi 4.
- **Leave Basar alone:** address the webcam by its stable path
  `/dev/v4l/by-id/usb-046d_*-video-index0`, never by `/dev/videoN`. The Pi's own
  camera and its `bcm2835` codec/ISP nodes already use `/dev/video10…23`, and
  `basar-daemon.service` owns the Pi camera.
- First check what the camera offers:
  `v4l2-ctl -d /dev/v4l/by-id/usb-046d_*-video-index0 --list-formats-ext`.
- Sender with GStreamer. This needs `sudo apt install gstreamer1.0-tools
  gstreamer1.0-plugins-good` on the Pi, which has only ffmpeg today:

  ```bash
  gst-launch-1.0 v4l2src device=/dev/v4l/by-id/usb-046d_XXXX-video-index0 ! image/jpeg,width=1280,height=720,framerate=30/1 ! rtpjpegpay mtu=1400 ! udpsink host=192.168.1.103 port=5000 sync=false
  ```
  For several receivers (laptop and Mac): `multiudpsink clients=192.168.1.103:5000,MAC_IP:5000`.
- Or ffmpeg with no new packages:
  `ffmpeg -f v4l2 -input_format mjpeg -video_size 1280x720 -framerate 30 -i /dev/v4l/by-id/… -c:v copy -f rtp rtp://192.168.1.103:5000?pkt_size=1400`.
  Check the image on the receiver because of the quant-table gotcha above. UVC
  JPEGs usually leave out Huffman tables (they rely on the standard ones), which
  is exactly what RTP/JPEG assumes.
- RFC 2435 limits frames to 2040×2040, so 1080p fits. At 1080p, expect 25–70
  Mbit/s. Use 720p or a lower camera JPEG quality if the link is tight. The Pi 4
  can also hardware-encode H.264 (`v4l2h264enc`, 1080p30) for around 5 Mbit/s.
  That costs a decode on each receiver and a little delay.
- Latency: the camera's own delay plus about 12 ms (measured above over home
  Wi-Fi).

### What Wi-Fi Direct changes

The stream itself does not change: it is just UDP to an IP address. What changes:
- **Addressing:** the P2P group gets its own subnet (the group owner hands out
  DHCP), so the sender must target the receiver's P2P-interface IP. Use mDNS
  discovery or fixed IPs on the group.
- **Unicast, not multicast:** Wi-Fi sends multicast at the slowest basic rate.
  Send one unicast stream per receiver (`multiudpsink`).
- **Bandwidth:** USB Wi-Fi dongles, especially on 2.4 GHz, may not sustain
  20–70 Mbit/s of MJPEG. Prefer 5 GHz, 720p, or H.264.
- **Loss:** a lost packet drops a whole JPEG frame. If loss is noticeable, add
  `rtpjitterbuffer` and/or FEC. Avoid TCP, since its retransmissions turn loss
  into stalls.
- Firewalls on the receivers must allow inbound UDP 5000 on the P2P interface.

## Prior art (web search, 2026-12-10)

A subagent searched GitHub and the web. It checked repo metadata through the
GitHub API but has not built or run any of these.

- **LemurCam** (github.com/steelbrain/LemurCam, MIT, active Nov 2026, macOS 14+)
  is very close to the planned Mac receiver: a CMIOExtension camera with a sink
  stream, fed by a helper app. It takes **RTSP** (H.264/H.265 via VideoToolbox,
  RTP over TCP/UDP) using its own pure-Swift IPCamKit library. It does **not**
  take bare RTP/UDP or MJPEG. If the Pi serves RTSP/H.264, it may need no Mac
  code at all. Otherwise, fork it and add an RTP/JPEG source.
- **pyvirtualcam** (github.com/letmaik/pyvirtualcam, GPL-2.0) pushes frames into
  OBS's installed macOS camera extension without OBS running, and into
  v4l2loopback on Linux. That makes a one-script receiver for both OSes possible.
  The catch: macOS users need OBS installed, and the camera is called "OBS
  Virtual Camera".
- **OBS's own mac-virtualcam** (GPL-2.0) and **ldenoue/cameraextension** (MIT,
  2022 sample) are references for the source+sink extension pattern if we write
  our own.
- **Linux:** no dedicated "network stream → v4l2loopback" daemon is worth
  adopting. DroidCam's Linux client uses its own protocol and fork. A thin
  GStreamer wrapper like `netcam-recv` is the norm.
- **Pi senders:** **mediamtx** (MIT, very active) serves RTSP/WebRTC/SRT from
  USB or Pi cameras. **v4l2rtspserver** (Unlicense) serves RTSP straight from a
  V4L2 device, including MJPEG passthrough.
- Closed products that do the same thing: NDI Virtual Input (with reported macOS
  15/26 extension bugs), DroidCam, Iriun, Camo, EpocCam.

**Decision this raises:** keep bare RTP/JPEG (lowest latency, no re-encode, our
own Mac extension or a LemurCam fork), or move the Pi to **RTSP** (mediamtx or
v4l2rtspserver). RTSP would let LemurCam work on the Mac unchanged, and
`netcam-recv` would switch to `rtspsrc`. RTSP can still carry MJPEG to Linux,
but LemurCam needs H.264.

## Left to do

1. Wire in the real Logitech camera on pi-bot (packages, by-id path, passthrough)
   and confirm the image and the quant-table behaviour.
2. Glass-to-glass latency with the real camera (stopwatch test).
3. Linux service: done (`netcam recv` + `packaging/linux/`). Still to do: run
   `install.sh` and confirm Chrome sees the camera after a reboot, with no
   restarts; mDNS discovery of senders; a `.deb`; hardware JPEG decode if CPU
   matters.
4. macOS backend in this repo: a `netcam.app` with a Swift Camera Extension,
   following LemurCam's source+sink pattern (MIT). It reuses the Rust core
   (built as a static library) for network, depacketizing and decode, so the
   stream logic is not written twice. Needs a paid Apple Developer account
   for signing.
5. Wi-Fi Direct link: bring up the P2P group, then re-measure bandwidth, loss and
   latency.
6. Optional: try Zoom and Cheese on Linux. They use the same V4L2 path that Chrome
   and ffmpeg already proved.
