//! Receive loop: UDP -> RTP -> JPEG -> YUYV -> camera. Never lets the camera
//! go quiet: while no stream arrives it shows a "no signal" card at the
//! configured frame rate, so apps keep the camera open and listed.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::camera::CameraOutput;
use crate::control;
use crate::frame;
use crate::rtp;
use crate::rtpjpeg::Depacketizer;

pub struct Config {
    pub listen: SocketAddr,
    pub fps: u32,
    /// After this long without a complete frame, switch to the no-signal card.
    pub idle: Duration,
    /// Sender to subscribe to ("host" or "host:port" of its control port).
    /// `None`: broadcast the heartbeat on the local network, so any sender
    /// there answers (zero configuration).
    pub from: Option<String>,
    pub verbose: bool,
    /// Read the sender's test-pattern latency stamp from each frame and log
    /// capture-to-display latency.
    pub measure: bool,
    /// When set to true, `run` returns (used by the C API's stop call).
    pub stop: Option<Arc<AtomicBool>>,
}

/// Bind the receive socket (fails if another receiver already has the port).
pub fn bind(listen: SocketAddr) -> Result<std::net::UdpSocket> {
    let sock = Socket::new(Domain::for_address(listen), Type::DGRAM, Some(Protocol::UDP))?;
    // One 1080p JPEG is ~100-300 packets; give the kernel room for a few frames.
    let _ = sock.set_recv_buffer_size(4 << 20);
    sock.bind(&listen.into()).with_context(|| format!("binding {listen}"))?;
    Ok(sock.into())
}

pub fn run(cfg: &Config, cam: &mut dyn CameraOutput) -> Result<()> {
    run_with_socket(cfg, bind(cfg.listen)?, cam)
}

pub fn run_with_socket(cfg: &Config, sock: std::net::UdpSocket, cam: &mut dyn CameraOutput) -> Result<()> {
    let period = Duration::from_secs_f64(1.0 / cfg.fps as f64);
    sock.set_read_timeout(Some(period / 2))?;

    let size = cam.size();
    let mut out = vec![0u8; size.yuyv_len()];
    let mut rgb = Vec::new();
    let mut pkt = vec![0u8; 65536];
    let mut depay = Depacketizer::new();
    let mut source: Option<(u32, SocketAddr)> = None;

    let mut last_frame: Option<Instant> = None;
    let mut next_idle = Instant::now();
    let mut idle_tick = 0u64;
    let mut decode_errors = 0u64;
    let mut stats_at = Instant::now() + Duration::from_secs(10);
    let mut frames_since = 0u64;
    let mut signal = false;
    let mut h264 = H264Rx::new();
    let mut last_key_request = Instant::now() - Duration::from_secs(1);
    let mut latencies: Vec<f64> = Vec::new();
    if cfg.from.is_none() {
        sock.set_broadcast(true)?;
    }
    let mut sub = Some(control::Subscription::new(cfg.from.as_deref(), control::Message::SubscribeVideo));
    let (mut t_decode, mut t_convert, mut t_write) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);

    eprintln!(
        "netcam: listening for RTP/JPEG on {}, writing {}x{} YUYV @ {} fps",
        cfg.listen, size.width, size.height, cfg.fps
    );

    loop {
        if cfg.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Ok(());
        }
        // Ask for video only while an app is actually using the camera, so the
        // sender's camera (and the Wi-Fi) are idle otherwise.
        if let Some(s) = sub.as_mut()
            && cam.in_use()
        {
            s.tick(&sock);
        }
        let now = Instant::now();
        let live = last_frame.is_some_and(|t| now - t < cfg.idle);
        if live != signal {
            signal = live;
            if live {
                let (w, h) = depay.size();
                if w > 0 {
                    eprintln!("netcam: stream up ({w}x{h} JPEG)");
                } else {
                    eprintln!("netcam: stream up (H.264)");
                }
            } else {
                eprintln!("netcam: no signal");
            }
            if !live {
                source = None;
                next_idle = now;
            }
        }
        if !live && now >= next_idle {
            frame::no_signal(size, idle_tick, &mut out);
            cam.write_frame(&out)?;
            idle_tick += 1;
            next_idle += period;
            if next_idle < now {
                next_idle = now + period;
            }
        }
        if now >= stats_at {
            if cfg.verbose || frames_since > 0 {
                eprintln!(
                    "netcam: {:.1} fps, {} frames, {} dropped (lost packets), {} undecodable | per frame: decode {:.1} ms, convert {:.1} ms, write {:.1} ms",
                    frames_since as f64 / 10.0,
                    depay.stats.frames,
                    depay.stats.dropped,
                    decode_errors,
                    ms(t_decode, frames_since),
                    ms(t_convert, frames_since),
                    ms(t_write, frames_since),
                );
                (t_decode, t_convert, t_write) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
                if cfg.measure && !latencies.is_empty() {
                    latencies.sort_by(|a, b| a.total_cmp(b));
                    let q = |f: f64| latencies[((latencies.len() - 1) as f64 * f) as usize];
                    eprintln!(
                        "netcam: latency (stamp to frame written) over {} frames: min {:.1} median {:.1} p95 {:.1} max {:.1} ms",
                        latencies.len(),
                        q(0.0),
                        q(0.5),
                        q(0.95),
                        q(1.0)
                    );
                    latencies.clear();
                }
            }
            frames_since = 0;
            stats_at = now + Duration::from_secs(10);
        }

        let (n, from) = match sock.recv_from(&mut pkt) {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                continue;
            }
            Err(e) => return Err(e).context("receiving"),
        };
        let Some((hdr, payload)) = rtp::parse(&pkt[..n]) else { continue };
        // Follow one sender at a time; another may take over once it goes quiet.
        match source {
            Some((ssrc, addr)) if ssrc != hdr.ssrc || addr != from => continue,
            Some(_) => {}
            None => {
                source = Some((hdr.ssrc, from));
                eprintln!("netcam: following sender {from} (ssrc {:08x})", hdr.ssrc);
            }
        }
        let t0 = Instant::now();
        let decoded = match hdr.payload_type {
            crate::rtpjpeg::PAYLOAD_TYPE => {
                let Some(jpeg) = depay.push(&hdr, payload) else { continue };
                decode_rgb(&jpeg, &mut rgb).map(|(w, h)| {
                    let t1 = Instant::now();
                    frame::rgb_to_yuyv(&rgb, w, h, size, &mut out);
                    t1
                })
            }
            crate::h264::PAYLOAD_TYPE => match h264.push(&hdr, payload, size, &mut out) {
                H264Step::Nothing => continue,
                H264Step::NeedKeyframe => {
                    // The sender's control port is where its packets come from.
                    if last_key_request.elapsed() > Duration::from_millis(500) {
                        let _ = sock.send_to(&control::encode(&control::Message::Keyframe), from);
                        last_key_request = Instant::now();
                        if cfg.verbose {
                            eprintln!("netcam: lost H.264 packets, asked {from} for a keyframe");
                        }
                    }
                    continue;
                }
                H264Step::Frame(r) => r,
            },
            _ => continue,
        };
        match decoded {
            Ok(t1) => {
                let t2 = Instant::now();
                cam.write_frame(&out)?;
                t_decode += t1 - t0;
                t_convert += t2 - t1;
                t_write += t2.elapsed();
                last_frame = Some(Instant::now());
                frames_since += 1;
                if cfg.measure
                    && let Some(st) = crate::stamp::read_yuyv(&out, size.width as usize)
                {
                    latencies.push(crate::stamp::age_ms(st, crate::stamp::now_us()));
                }
            }
            Err(e) => {
                decode_errors += 1;
                if cfg.verbose {
                    eprintln!("netcam: undecodable frame: {e}");
                }
            }
        }
    }
}

enum H264Step {
    Nothing,
    NeedKeyframe,
    /// Decoded and converted into `out`; carries the decode-finished time.
    Frame(Result<Instant>),
}

/// H.264 receive path: RTP -> access units -> OpenH264 -> YUYV.
struct H264Rx {
    depay: crate::h264::Depacketizer,
    #[cfg(feature = "h264")]
    decoder: Option<openh264::decoder::Decoder>,
    #[cfg_attr(feature = "h264", allow(dead_code))]
    warned: bool,
}

impl H264Rx {
    fn new() -> Self {
        Self {
            depay: crate::h264::Depacketizer::new(),
            #[cfg(feature = "h264")]
            decoder: None,
            warned: false,
        }
    }

    fn push(&mut self, hdr: &rtp::RtpHeader, payload: &[u8], size: frame::Size, out: &mut [u8]) -> H264Step {
        use crate::h264::Depacketized;
        let au = match self.depay.push(hdr, payload) {
            None => return H264Step::Nothing,
            Some(Depacketized::Lost) => return H264Step::NeedKeyframe,
            Some(Depacketized::Frame { au, .. }) => au,
        };
        #[cfg(feature = "h264")]
        {
            use openh264::formats::YUVSource;
            if self.decoder.is_none() {
                match openh264::decoder::Decoder::new() {
                    Ok(d) => self.decoder = Some(d),
                    Err(e) => return H264Step::Frame(Err(anyhow::anyhow!("H.264 decoder: {e}"))),
                }
            }
            let dec = self.decoder.as_mut().unwrap();
            match dec.decode(&au) {
                Ok(Some(yuv)) => {
                    let t1 = Instant::now();
                    let (w, h) = yuv.dimensions();
                    frame::yuv420_to_yuyv(yuv.y(), yuv.u(), yuv.v(), yuv.strides(), w, h, size, out);
                    H264Step::Frame(Ok(t1))
                }
                Ok(None) => H264Step::Nothing,
                Err(e) => H264Step::Frame(Err(anyhow::anyhow!("H.264 decode: {e}"))),
            }
        }
        #[cfg(not(feature = "h264"))]
        {
            let _ = (au, size, out);
            if !self.warned {
                self.warned = true;
                eprintln!("netcam: received H.264 but this build has no decoder (feature h264)");
            }
            H264Step::Nothing
        }
    }
}

fn ms(total: Duration, n: u64) -> f64 {
    if n == 0 { 0.0 } else { total.as_secs_f64() * 1000.0 / n as f64 }
}

fn decode_rgb(jpeg: &[u8], rgb: &mut Vec<u8>) -> Result<(usize, usize)> {
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_strict_mode(false);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(jpeg), opts);
    dec.decode_headers().map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (w, h) = dec.dimensions().ok_or_else(|| anyhow::anyhow!("no dimensions"))?;
    let need = dec.output_buffer_size().ok_or_else(|| anyhow::anyhow!("bad size"))?;
    rgb.resize(need, 0);
    dec.decode_into(rgb).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok((w, h))
}
