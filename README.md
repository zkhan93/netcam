# netcam

Share one camera over the network so every other computer sees it as a webcam
that is plugged straight in. Any app can then use it: browser calls, Zoom, OBS,
`ffplay`.

The plan: a USB webcam (Logitech HD 1080p) on the Raspberry Pi `pi-bot` sends
its picture as a plain IP stream. Each receiving computer turns that stream into
a virtual webcam. The stream is ordinary UDP, so it works the same over home
Wi-Fi, Ethernet, or a later Wi-Fi Direct link.

**Direction:** one repo and one program, `netcam`, with a native camera on
every OS. The shared core (network, RTP/JPEG, JPEG decode, "no signal" card)
is portable Rust. Only a small backend per OS is native: v4l2loopback on Linux
(done), a CoreMediaIO Camera Extension on macOS (written, not yet built), and
MFCreateVirtualCamera on Windows (optional). See "Prior art" below for why we
build rather than reuse.

**Status (2026-12-10):**
- **Pi → Linux works with the real camera.** The Logitech C920 on pi-bot
  (`netcam send`) shows up as the webcam `netcam` on this laptop (`netcam
  recv`, an installed boot service): 1280×720 at ~29.5 fps, no lost packets
  over home Wi-Fi, ~10% of one Pi core, ~40–60 Mbit/s.
- **Zero configuration:** receivers broadcast a subscription on the local
  network. The Pi streams to whoever subscribes, and closes the camera when
  nobody does.
- **Microphone (Linux):** the camera's own mic shows up as the input "netcam
  mic" in every app (PipeWire source). It sends uncompressed audio at the mic's
  native format (C920: 16-bit stereo, 32 kHz) in 2 ms packets. Latency is
  about 5 ms on one machine and about 15 ms Pi → app over home Wi-Fi with the
  default 10 ms jitter buffer.
- **Video only while watched:** the Linux receiver asks the Pi for video only
  while an app has the camera open, so the C920 and the Wi-Fi stay idle
  otherwise.
- **macOS works, camera and mic:** `netcam.app` and its Camera Extension, plus
  the "netcam mic" Core Audio plug-in (`macos/`, same Rust core through a C
  API), are built, signed and installed on the Mac. Teams and Photo Booth show
  the Pi's camera on demand, and the mic works in Teams.
- Earlier proofs and measurements are further down.

## Quick start: what to run where

| Machine | Do this once | Result |
|---|---|---|
| **Pi** (has the USB camera) | On the laptop: `packaging/pi/deploy.sh pi-bot` (asks for the Pi's sudo password) | `netcam-send.service`: idle until someone subscribes, then streams the first USB camera |
| **Linux** computer | `cargo build --release && sudo packaging/linux/install.sh`, then as yourself `systemctl --user restart netcam-mic` | `netcam.service`: camera "netcam" at `/dev/video10`, always present, live while an app uses it. `netcam-mic.service` (per user): input "netcam mic" |
| **Mac** | Build `macos/` in Xcode, copy to /Applications, click Install camera (`macos/README.md`) | Camera "netcam" in every app |

All machines must be on the same network (or Wi-Fi Direct group), and UDP
5000 (to receivers) and 5001 (to the Pi) must be open. Across routers, give
receivers `--from <pi address>`.

## The microphone

```bash
netcam send --mic auto            # default: the mic built into the camera being sent
netcam send --source none --mic hw:CARD=seeed4micvoicec,DEV=0   # any ALSA mic, no video
netcam mic                        # Linux receiver: PipeWire source "netcam mic"
netcam mic --latency-ms 6         # smaller jitter buffer: faster, needs a clean link
```

How it's built for low latency and full quality:
- **No codec.** 16-bit PCM (RTP "L16") at the mic's own rate and channel count,
  probed from ALSA. Nothing is resampled or compressed on the Pi. 2 ms packets
  are 500 packets/s, about 1.1 Mbit/s for the C920's 32 kHz stereo.
- **Capture:** `arecord` straight from the hardware device (`hw:`), with
  2 ms periods. `--mic auto` finds the camera's sound card through
  `/dev/snd/by-id`, by the same USB serial as the camera, so it never picks the
  Pi's other audio devices.
- **Receiver: PipeWire's own RTP module** (`module-rtp-source`), run by
  `netcam mic` in a small PipeWire client process. It creates the "netcam mic"
  source, keeps a jitter buffer of `--latency-ms` (default 10), and follows the
  Pi's clock with adaptive resampling, so there's no drift and no slowly
  growing delay. The graph runs in 2 ms blocks while the mic is in use.
- **Firewall-friendly:** `netcam mic` sends its heartbeat from UDP 5002,
  receives the audio there, and relays it to PipeWire on localhost. ufw treats
  the audio as a reply, as with the video, so no ports need opening. The relay
  also gives loss statistics.
- **Always on while `netcam mic` runs**, so push-to-talk never loses the first
  syllable. The cost is about 1 Mbit/s, and the room's audio on your LAN
  **unencrypted**.

Measured on 2026-12-10, with test clicks timed against the sender's wall clock,
read by an app (`pw-record`, unbuffered). The Pi's clock was about 4 ms behind
the laptop's (UDP time probe), so subtract ~4 ms from the Wi-Fi rows.

| Path | Jitter buffer | Latency median (p95) | Underruns in 18 s |
|---|---|---|---|
| same machine | 6 ms | 4.9 ms (10.9) | not counted |
| Pi → laptop, Wi-Fi, video idle | 4 ms | 14.2 ms (17.1) | 66 (crackle) |
| | 6 ms | 17.1 ms (21.5) | 4 |
| | **10 ms (default)** | **18.8 ms (21.9)** | **1** |
| | 20 ms | 37.2 ms (41.7) | 0 |
| Pi → laptop, Wi-Fi, **while video streamed** | 20 ms | 80 ms (85) | 0 (smaller buffers crackled) |

What limits it is the Wi-Fi, not the software. 45 Mbit/s of C920 video on the
same link pushed round trips to a 32 ms median (p95 99 ms, against 3–6 ms
idle). That's why video is now on-demand. This laptop also has **Wi-Fi power
saving on**, which makes the radio doze and pick up packets in bursts.
Turning it off (`sudo iw dev wlan0 set power_save off`, or
`wifi.powersave = 2` in NetworkManager) should allow a 6 ms buffer cleanly
(not yet measured). Wired or Wi-Fi Direct links may allow 4 ms.

### Raneen's desk mic

Raneen's `docs/DESK-MIC-SPEC.md` (proposed, not built) wants the ReSpeaker
4-mic array on the Pi to feed whichever desktop is in use, through a
Raneen-specific ZeroMQ source. netcam offers a simpler route: the Pi's mic
becomes a **system microphone** on each desktop ("netcam mic", or any `--name`),
and Raneen, Zoom or a browser simply picks it from the normal mic list. The
platform layer still owns the device, as AD-16 wants, and Raneen needs no
network-audio code.

Blocker on pi-bot today: `raneen-core.service` holds the ReSpeaker (card
`seeed4micvoicec`) exclusively through `arecord`, so netcam can't open it
alongside (checked; not touched). The options, for a later decision:
1. `raneen-core` captures through an ALSA `dsnoop` device, so netcam and
   Raneen share the array; or
2. netcam reads Raneen's planned ungated `pcm` stream instead of the device.

For dictation, the desk mic would run at 16 kHz (Raneen's format) or the
array's native rate, in 2 ms packets, with the same ~15 ms Wi-Fi latency.
macOS needs its own audio plug-in for this (an Audio Server Plug-in, like
BlackHole), which isn't built.

## netcam send: the camera side

```bash
netcam send --source auto                 # first USB camera, 1280x720 @ 30, waits for receivers
netcam send --source test                 # built-in colour bars, no camera
netcam send --source /dev/v4l/by-id/... --size 1920x1080 --to 192.168.1.103:5000   # always-on target
```

- Takes the camera's **own MJPEG** frames by V4L2 mmap streaming and packetizes
  them as RTP/JPEG: no decode, no re-encode (`src/capture/linux.rs`,
  `src/rtpjpeg_pay.rs`). Tests round-trip JPEGs through the packetizer and the
  receiver's depacketizer and check for identical pixels.
- **Subscriptions** (`src/control.rs`): a receiver sends `NETCAM/1 SUBSCRIBE`
  to UDP 5001 every second, from its RTP socket. By default it broadcasts this;
  with `--from HOST` it sends to that host. The sender streams to every address
  heard from in the last 4 s, opens the camera on the first subscriber, and
  closes it after the last one leaves. Tested over Wi-Fi with both broadcast
  and `--from`.
- `--source auto` uses the first `/dev/v4l/by-id/*-video-index0`: USB cameras
  only. The Pi's CSI camera (Basar's) is not listed there, so it can't be
  picked. It is looked up again on every subscribe, so replugging works.
- **Steady frame rate:** the C920 had `exposure_dynamic_framerate` on, so it
  dropped to 15 fps in a dim room. The sender turns it off, so the rate stays
  at 30 fps. Use `--allow-slow-exposure` to keep the brighter, slower mode.
- **C920 specifics:** it gives Cb and Cr separate but identical quantization
  tables, which RFC 2435 can't express directly. The sender accepts that case
  and refuses frames whose Cb and Cr tables really differ. It writes a DRI
  segment with interval 0, which is ignored. It uses standard Huffman tables.
- Frames are 4:2:2, about 150–250 KB each at 720p in a dim room, so 40–60
  Mbit/s at 30 fps. The C920 has no JPEG quality control. If a link can't carry
  that, the options are a lower `--size` or re-encoding on the Pi (not built).
- **Basar on pi-bot:** Basar's libcamera process keeps the C920's device node
  open (libcamera opens every camera when it's plugged in), but it streams only
  from the Pi camera. netcam captures the C920 alongside it without problems.
  Neither touches the other's camera.
- The Pi binary is a static `aarch64-unknown-linux-musl` build (1.3 MB),
  linked with Rust's bundled `rust-lld`, so no cross C toolchain is needed.
  `deploy.sh` builds it and installs it.

## netcam (Rust): the receiver

```bash
cargo build --release
./target/release/netcam recv                      # subscribe by broadcast; 0.0.0.0:5000 -> /dev/video10, 1280x720 @ 30
./target/release/netcam recv --from 192.168.1.104 # subscribe to one sender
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
| `src/`, `Cargo.toml` | The `netcam` program and library (Rust): `send`, `recv`, C API (`src/ffi.rs`). |
| `include/netcam.h` | C API header, used by the macOS Camera Extension. |
| `tests/c/` | C test of the API (`tests/c/run.sh`). |
| `packaging/linux/` | Receiver: `install.sh`, systemd unit, modprobe config. |
| `packaging/pi/` | Sender: `deploy.sh` (run on the laptop), `install.sh`, systemd unit. |
| `macos/` | `netcam.app` + Camera Extension (Xcode/XcodeGen); see `macos/README.md`. |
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

## macOS: background research (the build is in `macos/`)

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

## Pi side: earlier notes

The Pi side is now `netcam send` (above). Earlier alternatives, kept for
reference:
- GStreamer: `v4l2src device=/dev/v4l/by-id/… ! image/jpeg,width=1280,height=720,framerate=30/1 ! rtpjpegpay ! udpsink host=… port=5000`.
  This needs GStreamer installed on the Pi.
- ffmpeg: `ffmpeg -f v4l2 -input_format mjpeg … -c:v copy -f rtp rtp://…:5000`.
  Watch for the quant-table gotcha with GStreamer receivers. `netcam recv`
  handles it.
- The Pi 4 can hardware-encode H.264 (`v4l2h264enc`) at about 5 Mbit/s if
  bandwidth becomes the limit. That costs decode work on each receiver.

### What Wi-Fi Direct changes

The stream itself does not change: it is just UDP to an IP address. What changes:
- **Addressing:** the P2P group gets its own subnet (the group owner hands out
  DHCP). netcam's broadcast subscription finds the sender on whatever subnet
  the receiver is on, so no IPs need configuring.
- **Unicast, not multicast:** Wi-Fi sends multicast at the slowest basic rate.
  netcam already sends one unicast stream per subscribed receiver; only the
  1-per-second heartbeat is broadcast.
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

## H.264 (2026-12-11)

`netcam send --codec h264` re-encodes the camera's MJPEG to H.264 and sends it
as RTP (RFC 6184, payload 97). `netcam recv` decodes either codec (OpenH264,
feature `h264`, on by default) into the same YUYV path, so `/dev/video10`
and the Mac extension (after a rebuild) need no other change.
- **Encoders** (`--encoder`):
  - `hw`: Pi 4. CPU JPEG decode on `--decode-threads` threads, then the
    hardware H.264 encoder (`/dev/video11`).
  - `soft`: OpenH264, for tests and non-Pi senders.
  - `hw-decode`: all-hardware. Experimental; see below.
- **Low latency:** constrained baseline, no B-frames, SPS/PPS with every
  keyframe, a keyframe every 2 s, and a keyframe right away when a receiver
  joins or reports loss (`NETCAM/1 KEYFRAME`). After a loss the receiver
  drops frames until that keyframe arrives instead of showing smeared ones.
- **Measuring:** netcam's own test pattern carries the README's pixel time
  stamp, and `recv --measure` logs stamp-to-frame latency for any codec.

Measured with the real C920, pi-bot → this laptop over home Wi-Fi, no other
load on the link:

| | MJPEG passthrough | H.264 720p (`--decode-threads 3`) | H.264 1080p (3 threads) |
|---|---|---|---|
| Bitrate per receiver | 74-88 Mbit/s | **4.4-4.7 Mbit/s** | **3.3 Mbit/s** |
| Frame rate | 23-27 fps (Wi-Fi-bound) | 26 fps | 12 fps |
| Capture to last packet sent (Pi) | ~37 ms | **27-29 ms** | ~75 ms |
| Lost packets | few | 0 | 0 |
| Pi CPU (netcam) | ~0.1 core | ~2 cores | ~1.9 cores |
| Receiver decode (laptop) | 4-8 ms | 6-7 ms | 11-15 ms |

Locally (OpenH264 software encoder, 1080p test pattern), stamp to decoded
frame was 41 ms median, p95 44 ms, almost all of it the software encode.

What limits it, and what was learnt on the way:
- **The CPU JPEG decode is the limit.** Real C920 frames take 46 ms (720p)
  and 91 ms (1080p) to decode on one Pi 4 core, NEON included
  (`netcam decode-bench`). 1080p30 would need about 3 cores, which isn't
  available with Basar on the same Pi.
- **The hardware encoder is fast**: 36 fps at 1080p (`netcam hw-test`, the
  same as ffmpeg's `h264_v4l2m2m`). But **CBR mode makes it ~5x slower**
  (6.9 fps), or it fails to start. netcam uses VBR at the target bitrate.
- **The hardware MJPEG decoder** (`/dev/video10`, `--encoder hw-decode`)
  never consumed a frame in two tries. Each time, stopping it wedged the
  VideoCore codec firmware until a reboot ("Failed disabling i/p port",
  kernel WARNING in `__vb2_queue_cancel`). After the first wedge Basar's ISP
  camera kept running. **After the second, the ISP failed too** ("bcm2835-isp:
  Failed vchiq_mmal_port_set_format ... ret -62"; libcamera "Unable to set
  format"), so Basar's camera was down until the Pi rebooted. netcam now
  refuses `--encoder hw-decode` unless `NETCAM_I_ACCEPT_FIRMWARE_WEDGE=1` is
  set, and `hw-test` only tests the encoder. Per the driver source, a decoder must get `V4L2_DEC_CMD_STOP` and a
  drain before STREAMOFF. A plausible cause, not yet tested: the firmware's
  MJPEG decode may not take 4:2:2 JPEGs, which is what the C920 sends.
  Debian's ffmpeg doesn't offer `mjpeg_v4l2m2m` at all. Don't use it
  without a plan for reboots.
- `basar-daemon` on pi-bot is **disabled** at boot: after a Pi reboot it has
  to be started by hand.
- **No firmware update fixes the decoder** (research, 2026-12-11). pi-bot
  already runs the newest firmware (2026-09-15). The same hang is open
  upstream on 2026 firmware with 6.12 and 6.18 kernels, and it happens even
  on valid JPEGs with full Huffman tables (raspberrypi/linux#5142, #7163,
  #7675; pikvm/pikvm#1704). Stay on CPU decode.

### Deployed: H.264 everywhere (2026-12-11)

`netcam-send.service` on pi-bot now runs `--codec h264 --encoder hw
--bitrate 6M --decode-threads 3` at 720p. Every receiver needs this version,
because older ones only understand MJPEG. Measured pi-bot → laptop with the
real camera on 2026-12-12:

| | MJPEG (before) | H.264 (now) |
|---|---|---|
| Wi-Fi per receiver | 74-88 Mbit/s | **4.3-4.6 Mbit/s** |
| Ping to the Pi while streaming (median / p95) | 32 / 99 ms | **5.1 / 11 ms** (idle: 4.5 / 8) |
| Frame rate | 30 fps | 21-23 fps (Pi CPU is full: 2.5% idle) |
| Pi, capture to sent | a few ms | 33-41 ms |

### Several receivers

Capture, JPEG decode and H.264 encode run **once per frame, whatever the
number of receivers**. Each receiver then gets its own copy of the packets
(unicast). An extra receiver costs about 4.5 Mbit/s of Wi-Fi and **about
0.7 ms of Pi CPU per frame** (the stats line's `send ... CPU` figure, which
is thread CPU time, not wall time). Several apps on one machine share that
machine's single receiver and cost the Pi nothing.

Batching the sends with `sendmmsg` was tried and A/B-tested on pi-bot, and it
**did not help**. Send CPU per frame for 1 / 4 receivers:

| | 1 receiver | 4 receivers |
|---|---|---|
| One `sendmsg` per packet (kept) | 0.8 ms | 2.1-3.0 ms |
| `sendmmsg` batch | 1.0 ms | 2.4-3.4 ms |

The per-packet cost is the kernel's UDP/IP stack and the Wi-Fi driver, not
the system-call entry. Wall-clock send time is about twice the CPU time
because the send thread waits for a free core on the saturated Pi. Only
multicast would make the Pi's radio send once, and on Wi-Fi it goes out at
the basic rate without retries, so netcam stays on unicast.

## The camera moved to a Pi 5 (2026-12-14)

The C920 now hangs off `pi5` (Raspberry Pi 5, Debian 13 trixie,
192.168.1.110). pi-bot's `netcam-send` is stopped and disabled.
- **Clients need no change.** Every receiver finds the sender by broadcast
  (the laptop camera and mic, and the Mac camera and mic). Only one sender
  may answer on the network, which is why pi-bot's is disabled.
- **The Pi 5 has no H.264 encoder**, only an HEVC decoder. It encodes with
  OpenH264 in software, so `deploy.sh` has the Pi build netcam itself from
  GitHub (HTTPS clone, Rust from rustup in `~/.cargo`) instead of copying the
  static Pi 4 build.
- **IPv6 is broken on the Pi 5's network** (downloads stalled at ~20 KB/s and
  then 0; IPv4 runs at 9-16 MB/s). rustup had to be installed with
  `RUSTUP_USE_CURL=1` so it fell back to IPv4.
- The Pi 5's Wi-Fi signal is weak (-64 dBm, link quality 46/70). The
  laptop ↔ Pi 5 link still carried 60-85 Mbit/s (scp of 20 MB).

1080p30 in software, real C920, Pi 5 → laptop:

| OpenH264 on the Pi 5, 1080p | fps | encode ms/frame | Pi CPU busy |
|---|---|---|---|
| One thread: decode, convert, encode | 13.8 | 72 | ~25% |
| JPEG decode + RGB→I420 on a 2-thread pool | 22.9 | 43 | 41% |
| + 4 encoder threads, ≤1200-byte slices (**default**) | **30.0** | **19** | 51% |
| + low complexity (not used: quality) | 30.0 | 16 | 44% |

A real 1080p C920 JPEG decodes in 17.6 ms on one Pi 5 core (91 ms on the
Pi 4). At 720p the single-thread encoder already held 30 fps (33 ms per frame).

The final build gives 30.0 fps sent, 29.9-30.0 fps received, 0 lost, and
4.5 ms decode on the laptop. True capture-to-sent is **about 45 ms**
(p100 ~90 ms). Before 2026-12-14 the stat paired a pipelined encoder's
output with the frame just captured, which understated it by up to a frame.
The Pi 4 numbers above have the same flaw. About 10 ms of the 45 is a decoded
frame waiting for the next camera frame before it is encoded.

Sender, Linux receiver and Mac camera now default to 1920x1080 (on a Pi 4,
`install.sh` writes a 720p override to `/etc/default/netcam-send`).

## Left to do

0. **Pi:** re-run `packaging/pi/deploy.sh pi-bot`. The unit installed before
   the mic fix blocks ALSA devices, so the Pi's mic can't open.
1. Done 2026-12-10: both services installed (`netcam-send` on pi-bot, `netcam`
   on this laptop). With nothing configured, the laptop found the Pi by
   broadcast. The Pi streams the C920 at 29.4 fps (43–46 Mbit/s) and the laptop
   writes 29.2 fps into `/dev/video10`, with 1 lost frame at startup and none
   after. Still to check: after a reboot of both, the camera comes up with no
   manual steps.
2. (merged into 1)
3. **macOS:** video done 2026-12-10 (see `macos/README.md`). Next: the
   microphone as a Core Audio Audio Server Plug-in; Developer ID signing and
   notarization for other Macs.
4. Glass-to-glass latency with the real camera (stopwatch test). End-to-end
   software latency was measured only with the stamped test sender (~5–12 ms).
5. Bandwidth: 40–60 Mbit/s for 720p30 from the C920. Fine on home Wi-Fi so far;
   measure on the Wi-Fi Direct link, and add a re-encode/quality option on the
   Pi if needed.
6. Wi-Fi Direct link: bring up the P2P group, then re-measure bandwidth, loss
   and latency.
7. Linux extras: a `.deb`, mDNS names, hardware JPEG decode if CPU matters,
   Zoom/Cheese spot checks.
8. Optional: a Windows backend (MFCreateVirtualCamera).
9. Mic: measure with Wi-Fi power saving off; decide how the ReSpeaker is
   shared with raneen-core (see "Raneen's desk mic"); a macOS Audio Server
   Plug-in; optional on-demand mode and encryption for the audio.
