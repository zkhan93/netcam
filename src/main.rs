//! netcam: share a camera over the network and show it as a native webcam.

use netcam::{audio, camera, capture, control, frame, recv, send};

use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const HELP: &str = "\
netcam - share a camera over the network as a native webcam

USAGE:
    netcam send [OPTIONS]               (on the computer with the camera)
    netcam recv [OPTIONS]               (on each computer that wants the webcam)
    netcam mic [OPTIONS]                (Linux, per user: the camera's mic as a microphone)

Receivers subscribe to the sender (heartbeat to its UDP control port every
second); the sender streams to all subscribers and closes the camera when
there are none.

SEND OPTIONS:
    --control-port N UDP port receivers subscribe on          [default: 5001]
    --to HOST:PORT   also stream to this receiver, always (no subscription);
                     repeat for several
    --source SRC     camera device, e.g. /dev/v4l/by-id/usb-046d_...-video-index0,
                     'auto' for the first USB camera, or 'test' for a
                     built-in test pattern                    [default: test]
    --size WxH       capture size to ask the camera for       [default: 1280x720]
    --fps N          capture frame rate to ask for            [default: 30]
    --mtu N          max RTP packet size in bytes             [default: 1400]
    --codec C        'mjpeg' (camera JPEGs as-is) or 'h264'    [default: mjpeg]
    --encoder E      for h264: 'hw' (Pi 4: CPU JPEG decode + hardware H.264),
                     'hw-decode' (all hardware; experimental), 'soft' (OpenH264),
                     'auto' (hw on a Pi 4, else soft)          [default: auto]
    --bitrate N      H.264 bitrate, e.g. 8M                    [default: 8M]
    --source none    send no video (microphone only)
    --mic MIC        'auto' = the camera's own mic, an ALSA device such as
                     hw:CARD=C920,DEV=0, 'test' (clicks), or 'none' [default: auto]
    --mic-rate N, --mic-channels N   override the mic format [default: the mic's best]
    --allow-slow-exposure  let the camera drop its frame rate in dim light
                     (brighter picture; netcam keeps the rate steady by default)

RECV OPTIONS:
    --from HOST[:PORT]  sender to subscribe to, e.g. 192.168.1.104
                     [default: broadcast on the local network; any netcam
                     sender there answers]
    --listen ADDR    UDP address to receive RTP/JPEG on       [default: 0.0.0.0:5000]
    --device PATH    virtual camera device (Linux)             [default: /dev/video10]
    --null           decode but don't write to a camera (testing)
    --size WxH       camera resolution apps see                [default: 1280x720]
    --fps N          camera frame rate apps see                [default: 30]
    --idle-ms N      show 'no signal' after N ms silence       [default: 1000]
    --measure        read the test pattern's latency stamp from each frame
                     and log capture-to-display latency (sender: --source test)

MIC OPTIONS (netcam mic):
    --from HOST[:PORT]  sender to subscribe to             [default: broadcast]
    --port N         UDP port for the audio stream            [default: 5002]
    --latency-ms N   jitter buffer: lower = faster, higher = safer on Wi-Fi [default: 10]
    --name TEXT      name apps show for the microphone        [default: netcam mic]

    -v, --verbose    log every problem
    -h, --help       this help
    -V, --version    version
";

fn main() -> Result<()> {
    use lexopt::prelude::*;
    let mut p = lexopt::Parser::from_env();
    let mut cmd = None;
    let mut listen = "0.0.0.0:5000".to_string();
    let mut device = "/dev/video10".to_string();
    let mut null = false;
    let mut size: frame::Size = "1280x720".parse().unwrap();
    let mut fps = 30u32;
    let mut idle_ms = 1000u64;
    let mut verbose = false;
    let mut to: Vec<String> = Vec::new();
    let mut source = "test".to_string();
    let mut mtu = 1400usize;
    let mut slow_exposure = false;
    let mut from: Option<String> = None;
    let mut control_port = control::DEFAULT_PORT;
    let mut mic = "auto".to_string();
    let mut mic_rate: Option<u32> = None;
    let mut mic_channels: Option<u16> = None;
    let mut port: Option<u16> = None;
    let mut latency_ms = 10u32;
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables, unused_assignments))]
    let mut name = "netcam mic".to_string();
    let mut seconds = 20u64;
    let mut codec = "mjpeg".to_string();
    let mut encoder = "auto".to_string();
    let mut bitrate = 8_000_000u32;
    let mut measure = false;

    while let Some(arg) = p.next()? {
        match arg {
            Short('h') | Long("help") => {
                print!("{HELP}");
                return Ok(());
            }
            Short('V') | Long("version") => {
                println!("netcam {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Long("listen") => listen = p.value()?.string()?,
            Long("device") => device = p.value()?.string()?,
            Long("null") => null = true,
            Long("size") => size = p.value()?.string()?.parse().map_err(anyhow::Error::msg)?,
            Long("fps") => fps = p.value()?.parse()?,
            Long("idle-ms") => idle_ms = p.value()?.parse()?,
            Long("to") => to.push(p.value()?.string()?),
            Long("source") => source = p.value()?.string()?,
            Long("mtu") => mtu = p.value()?.parse()?,
            Long("allow-slow-exposure") => slow_exposure = true,
            Long("from") => from = Some(p.value()?.string()?),
            Long("mic") => mic = p.value()?.string()?,
            Long("mic-rate") => mic_rate = Some(p.value()?.parse()?),
            Long("mic-channels") => mic_channels = Some(p.value()?.parse()?),
            Long("port") => port = Some(p.value()?.parse()?),
            Long("latency-ms") => latency_ms = p.value()?.parse()?,
            Long("name") => name = p.value()?.string()?,
            Long("seconds") => seconds = p.value()?.parse()?,
            Long("codec") => codec = p.value()?.string()?,
            Long("encoder") => encoder = p.value()?.string()?,
            Long("bitrate") => bitrate = parse_bitrate(&p.value()?.string()?)?,
            Long("measure") => measure = true,
            Long("control-port") => control_port = p.value()?.parse()?,
            Short('v') | Long("verbose") => verbose = true,
            Value(v) if cmd.is_none() => cmd = Some(v.string()?),
            _ => return Err(arg.unexpected().into()),
        }
    }
    if fps == 0 {
        bail!("--fps must be at least 1");
    }

    match cmd.as_deref() {
        Some("recv") => {
            let cfg = recv::Config {
                listen: listen.parse()?,
                fps,
                idle: Duration::from_millis(idle_ms),
                from,
                verbose,
                measure,
                stop: None,
            };
            let mut cam = open_camera(&device, null, size, fps)?;
            recv::run(&cfg, cam.as_mut())
        }
        Some("send") => {
            let to = to
                .iter()
                .map(|t| resolve(t))
                .collect::<Result<Vec<SocketAddr>>>()?;
            let video: Option<(Box<send::SourceFactory>, send::Codec)> = if source == "none" {
                None
            } else {
                let src = source.clone();
                let open: Box<send::SourceFactory> = Box::new(move || open_source(&src, size, fps, !slow_exposure));
                Some((open, make_codec(&codec, &encoder, size, fps, bitrate)?))
            };
            let audio = audio_factory(&mic, &source, mic_rate, mic_channels)?;
            if video.is_none() && audio.is_none() {
                bail!("nothing to send: --source none and no microphone");
            }
            send::run(&send::Config { to, control_port, mtu, verbose }, video, audio)
        }
        #[cfg(target_os = "linux")]
        Some("hw-test") => hw_test(size, fps, seconds),
        Some("decode-bench") => decode_bench(size, seconds),
        Some("audio-probe") => audio_probe(from, port.unwrap_or(control::DEFAULT_AUDIO_PORT), latency_ms, seconds),
        #[cfg(target_os = "linux")]
        Some("mic") => netcam::mic::run(&netcam::mic::Config {
            from,
            port: port.unwrap_or(control::DEFAULT_AUDIO_PORT),
            latency_ms,
            name,
        }),
        _ => {
            eprint!("{HELP}");
            std::process::exit(2);
        }
    }
}

fn parse_bitrate(s: &str) -> Result<u32> {
    let (num, mult) = match s.strip_suffix(['M', 'm']) {
        Some(n) => (n, 1_000_000.0),
        None => match s.strip_suffix(['K', 'k']) {
            Some(n) => (n, 1_000.0),
            None => (s, 1.0),
        },
    };
    Ok((num.parse::<f64>().context("bad --bitrate")? * mult) as u32)
}

/// `--codec` / `--encoder`: how `netcam send` puts video on the wire.
fn make_codec(codec: &str, encoder: &str, size: frame::Size, fps: u32, bitrate: u32) -> Result<send::Codec> {
    match codec {
        "mjpeg" | "jpeg" => Ok(send::Codec::Mjpeg),
        "h264" => {
            let enc = if encoder == "auto" {
                if pi_encoder_present() { "hw" } else { "soft" }
            } else {
                encoder
            };
            let (w, h) = (size.width, size.height);
            let make: Box<send::EncoderFactory> = match enc {
                #[cfg(target_os = "linux")]
                "hw" => Box::new(move || {
                    Ok(Box::new(netcam::m2m::HwH264::new_sw_decode(w, h, fps, bitrate)?) as Box<dyn netcam::encode::VideoEncoder>)
                }),
                #[cfg(target_os = "linux")]
                "hw-decode" => Box::new(move || {
                    Ok(Box::new(netcam::m2m::HwH264::new(w, h, fps, bitrate)?) as Box<dyn netcam::encode::VideoEncoder>)
                }),
                #[cfg(feature = "h264")]
                "soft" => {
                    let _ = (w, h);
                    Box::new(move || {
                        Ok(Box::new(netcam::encode::SoftH264::new(fps, bitrate)?) as Box<dyn netcam::encode::VideoEncoder>)
                    })
                }
                other => bail!("encoder '{other}' isn't available in this build (try hw, hw-decode or soft)"),
            };
            Ok(send::Codec::H264(make))
        }
        other => bail!("unknown --codec {other} (mjpeg or h264)"),
    }
}

fn pi_encoder_present() -> bool {
    std::fs::read_to_string("/sys/class/video4linux/video11/name").is_ok_and(|n| n.trim() == "bcm2835-codec-encode")
}

fn resolve(t: &str) -> Result<SocketAddr> {
    let with_port = if t.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        t.to_string()
    } else {
        format!("{t}:5000")
    };
    with_port
        .to_socket_addrs()
        .with_context(|| format!("resolving {t}"))?
        .next()
        .with_context(|| format!("no address for {t}"))
}

/// What `netcam send` captures audio from (`--mic`).
fn audio_factory(
    mic: &str,
    source: &str,
    rate: Option<u32>,
    channels: Option<u16>,
) -> Result<Option<Box<send::AudioFactory>>> {
    match mic {
        "none" => Ok(None),
        "test" => {
            let (r, c) = (rate.unwrap_or(48000), channels.unwrap_or(2));
            eprintln!("netcam: microphone: test clicks, {r} Hz {c} ch");
            Ok(Some(Box::new(move || Ok(Box::new(audio::ClickTrack::new(r, c)) as Box<dyn audio::AudioSource>))))
        }
        _ => {
            #[cfg(target_os = "linux")]
            {
                let device = if mic == "auto" {
                    // The microphone built into the camera being sent.
                    let cam = match source {
                        "test" | "none" => None,
                        "auto" => capture::linux::find_usb_camera().ok(),
                        path => Some(path.to_string()),
                    };
                    match cam.as_deref().and_then(audio::camera_mic_device) {
                        Some(d) => d,
                        None => {
                            eprintln!("netcam: microphone: none (the camera has no mic; use --mic DEVICE)");
                            return Ok(None);
                        }
                    }
                } else {
                    mic.to_string()
                };
                eprintln!("netcam: microphone: {device}");
                let mut known = rate.zip(channels);
                Ok(Some(Box::new(move || {
                    let (r, c) = match known {
                        Some(rc) => rc,
                        None => {
                            let (pr, pc) = audio::probe_alsa(&device)?;
                            let rc = (rate.unwrap_or(pr), channels.unwrap_or(pc));
                            known = Some(rc);
                            rc
                        }
                    };
                    Ok(Box::new(audio::Arecord::open(&device, r, c)?) as Box<dyn audio::AudioSource>)
                })))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (source, rate, channels);
                bail!("microphone capture is Linux-only for now; use --mic test or none")
            }
        }
    }
}

/// Encode the test pattern through the Pi's hardware MJPEG decoder + H.264
/// encoder; report speed and bitrate, and save /tmp/netcam-hw-test.h264.
#[cfg(target_os = "linux")]
fn hw_test(size: frame::Size, fps: u32, seconds: u64) -> Result<()> {
    use capture::FrameSource;
    use std::io::Write;
    let mut src = capture::TestPattern::new(size, fps);
    let mut hw = netcam::m2m::HwH264::new(size.width, size.height, fps, 8_000_000)?;
    eprintln!("hw-test: pipeline up, {}x{} (decoder layout)", hw.width, hw.height);
    let mut file = std::fs::File::create("/tmp/netcam-hw-test.h264")?;
    let (mut frames_in, mut frames_out, mut keys, mut bytes) = (0u64, 0u64, 0u64, 0u64);
    let mut lat = Vec::new();
    let mut jpeg = Vec::new();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        src.next_frame(&mut jpeg)?;
        let t0 = std::time::Instant::now();
        let out = hw.encode(&jpeg)?;
        frames_in += 1;
        for f in out {
            lat.push(t0.elapsed().as_secs_f64() * 1e3);
            frames_out += 1;
            keys += f.keyframe as u64;
            bytes += f.data.len() as u64;
            file.write_all(&f.data)?;
        }
        if frames_in == fps as u64 {
            hw.force_keyframe();
        }
    }
    lat.sort_by(|a, b| a.total_cmp(b));
    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "hw-test: {frames_in} in, {frames_out} out, {keys} keyframes, {:.1} fps, {:.2} Mbit/s, \
         decode+encode latency median {:.1} ms, p95 {:.1} ms",
        frames_out as f64 / secs,
        bytes as f64 * 8.0 / secs / 1e6,
        lat.get(lat.len() / 2).copied().unwrap_or(0.0),
        lat.get(lat.len() * 95 / 100).copied().unwrap_or(0.0),
    );
    Ok(())
}

/// CPU-only: how fast this machine decodes camera-sized JPEGs to RGB (for the
/// software-decode + hardware-encode path on the Pi). Uses a real frame from
/// a file if NETCAM_BENCH_JPEG is set, else the test pattern.
fn decode_bench(size: frame::Size, seconds: u64) -> Result<()> {
    use capture::FrameSource;
    let jpeg = match std::env::var("NETCAM_BENCH_JPEG") {
        Ok(p) => std::fs::read(p)?,
        Err(_) => {
            let mut j = Vec::new();
            capture::TestPattern::new(size, 30).next_frame(&mut j)?;
            j
        }
    };
    let mut rgb = Vec::new();
    let (mut n, start) = (0u64, std::time::Instant::now());
    let mut times = Vec::new();
    while start.elapsed() < Duration::from_secs(seconds) {
        let t = std::time::Instant::now();
        let opts = zune_core::options::DecoderOptions::default().jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::RGB);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(&jpeg), opts);
        d.decode_headers().map_err(|e| anyhow::anyhow!("{e:?}"))?;
        rgb.resize(d.output_buffer_size().unwrap_or(0), 0);
        d.decode_into(&mut rgb).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        times.push(t.elapsed().as_secs_f64() * 1e3);
        n += 1;
    }
    times.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "decode-bench: {} KB JPEG, {n} decodes, median {:.1} ms, p95 {:.1} ms ({:.0} fps on one core)",
        jpeg.len() / 1024,
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        1000.0 / times[times.len() / 2]
    );
    Ok(())
}

/// Reads the network microphone the way the macOS Core Audio plug-in does
/// (48 kHz stereo, 2 ms blocks on a wall-clock schedule) and reports the
/// latency of the sender's test clicks (`netcam send --mic test`), which
/// fire at every 100 ms of the sender's wall clock.
fn audio_probe(from: Option<String>, port: u16, latency_ms: u32, seconds: u64) -> Result<()> {
    use netcam::audio_rx;
    use std::sync::atomic::Ordering;
    let shared = audio_rx::new_shared(1000);
    shared.active.store(true, Ordering::Relaxed);
    let cfg = audio_rx::Config {
        listen: std::net::SocketAddr::from(([0, 0, 0, 0], port)),
        from,
        linger: Duration::from_secs(1),
    };
    let _net = audio_rx::spawn_network(cfg, shared.clone())?;
    let mut reader = audio_rx::Reader::new(shared.clone(), 48000, latency_ms);
    let mut out = vec![0f32; 96 * 2];
    let start = std::time::Instant::now();
    let mut next = start;
    let (mut ages, mut prev, mut real_total) = (Vec::new(), 0f32, 0u64);
    let mut level = 0f64;
    let mut nsamp = 0u64;
    while start.elapsed() < Duration::from_secs(seconds) {
        next += Duration::from_millis(2);
        if let Some(d) = next.checked_duration_since(std::time::Instant::now()) {
            std::thread::sleep(d);
        }
        let now_ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        real_total += reader.read(&mut out) as u64;
        for (j, fr) in out.chunks_exact(2).enumerate() {
            let v = fr[0];
            level += (v * v) as f64;
            nsamp += 1;
            if v > 0.45 && prev <= 0.45 && start.elapsed() > Duration::from_secs(3) {
                let t = now_ns + j as u128 * 1_000_000_000 / 48000;
                ages.push((t % 100_000_000) as f64 / 1e6);
            }
            prev = v;
        }
    }
    let rms_db = 10.0 * (level / nsamp.max(1) as f64).max(1e-12).log10();
    eprintln!(
        "audio-probe: {:.1} s of received audio, level {rms_db:.1} dBFS, packets {}, lost {}, underruns {}, link jitter now {:.1} ms, buffered {:.1} ms",
        real_total as f64 / 48000.0,
        shared.packets.load(Ordering::Relaxed),
        shared.lost_packets.load(Ordering::Relaxed),
        shared.underruns.load(Ordering::Relaxed),
        shared.jitter_us.load(Ordering::Relaxed) as f64 / 1000.0,
        shared.buffered_us.load(Ordering::Relaxed) as f64 / 1000.0
    );
    if !ages.is_empty() {
        ages.sort_by(|a, b| a.total_cmp(b));
        let q = |f: f64| ages[((ages.len() - 1) as f64 * f) as usize];
        eprintln!(
            "audio-probe: {} clicks, latency ms: min {:.1} median {:.1} p95 {:.1} max {:.1} (sender clock vs ours, mod 100 ms)",
            ages.len(),
            q(0.0),
            q(0.5),
            q(0.95),
            q(1.0)
        );
    }
    Ok(())
}

fn open_source(source: &str, size: frame::Size, fps: u32, steady_fps: bool) -> Result<Box<dyn capture::FrameSource>> {
    if source == "test" {
        eprintln!("netcam: source: test pattern {}x{} @ {fps}", size.width, size.height);
        return Ok(Box::new(capture::TestPattern::new(size, fps)));
    }
    #[cfg(target_os = "linux")]
    {
        let path = if source == "auto" { capture::linux::find_usb_camera()? } else { source.to_string() };
        let source = path.as_str();
        let cam = capture::linux::V4l2Mjpeg::open(source, size, fps, steady_fps)?;
        eprintln!(
            "netcam: source: \"{}\" {source}, MJPEG {}x{} @ {:.0} fps",
            cam.card, cam.size.width, cam.size.height, cam.fps
        );
        Ok(Box::new(cam))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = steady_fps;
        bail!("camera capture is Linux-only for now; use --source test")
    }
}

fn open_camera(device: &str, null: bool, size: frame::Size, fps: u32) -> Result<Box<dyn camera::CameraOutput>> {
    if null {
        return Ok(Box::new(camera::NullOutput(size)));
    }
    #[cfg(target_os = "linux")]
    {
        let cam = camera::linux::Loopback::open(device, size, fps)?;
        eprintln!("netcam: camera \"{}\" at {device}", cam.card);
        Ok(Box::new(cam))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, fps);
        bail!("no virtual camera backend for this OS yet; use --null");
    }
}
