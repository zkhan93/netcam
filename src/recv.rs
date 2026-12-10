//! Receive loop: UDP -> RTP -> JPEG -> YUYV -> camera. Never lets the camera
//! go quiet: while no stream arrives it shows a "no signal" card at the
//! configured frame rate, so apps keep the camera open and listed.

use std::net::{SocketAddr, ToSocketAddrs};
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
    /// When set to true, `run` returns (used by the C API's stop call).
    pub stop: Option<Arc<AtomicBool>>,
}

/// Sends the subscription heartbeat to the sender, re-resolving its name now
/// and then (DHCP, mDNS names, a Pi that moves networks).
struct Subscription {
    target: String,
    addr: Option<SocketAddr>,
    resolved_at: Option<Instant>,
    next: Instant,
    warned: bool,
}

impl Subscription {
    fn new(from: &str) -> Self {
        let target = if from.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
            from.to_string()
        } else {
            format!("{from}:{}", control::DEFAULT_PORT)
        };
        Self { target, addr: None, resolved_at: None, next: Instant::now(), warned: false }
    }

    fn tick(&mut self, sock: &std::net::UdpSocket) {
        let now = Instant::now();
        if now < self.next {
            return;
        }
        self.next = now + control::INTERVAL;
        if self.resolved_at.is_none_or(|t| now - t > Duration::from_secs(30)) || self.addr.is_none() {
            self.resolved_at = Some(now);
            match self.target.to_socket_addrs().map(|mut a| a.find(|a| a.is_ipv4())) {
                Ok(Some(a)) => {
                    if self.addr != Some(a) {
                        eprintln!("netcam: subscribing to {} ({a})", self.target);
                    }
                    self.addr = Some(a);
                    self.warned = false;
                }
                _ if !self.warned => {
                    eprintln!("netcam: cannot resolve {} yet; will keep trying", self.target);
                    self.warned = true;
                }
                _ => {}
            }
        }
        if let Some(a) = self.addr {
            let _ = sock.send_to(control::HEARTBEAT, a);
        }
    }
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
    let target = cfg.from.clone().unwrap_or_else(|| format!("255.255.255.255:{}", control::DEFAULT_PORT));
    if cfg.from.is_none() {
        sock.set_broadcast(true)?;
    }
    let mut sub = Some(Subscription::new(&target));
    let (mut t_decode, mut t_convert, mut t_write) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);

    eprintln!(
        "netcam: listening for RTP/JPEG on {}, writing {}x{} YUYV @ {} fps",
        cfg.listen, size.width, size.height, cfg.fps
    );

    loop {
        if cfg.stop.as_ref().is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Ok(());
        }
        if let Some(s) = sub.as_mut() {
            s.tick(&sock);
        }
        let now = Instant::now();
        let live = last_frame.is_some_and(|t| now - t < cfg.idle);
        if live != signal {
            signal = live;
            if live {
                let (w, h) = depay.size();
                eprintln!("netcam: stream up ({w}x{h} JPEG)");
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
        let Some(jpeg) = depay.push(&hdr, payload) else { continue };

        let t0 = Instant::now();
        match decode_rgb(&jpeg, &mut rgb) {
            Ok((w, h)) => {
                let t1 = Instant::now();
                frame::rgb_to_yuyv(&rgb, w, h, size, &mut out);
                let t2 = Instant::now();
                cam.write_frame(&out)?;
                t_decode += t1 - t0;
                t_convert += t2 - t1;
                t_write += t2.elapsed();
                last_frame = Some(Instant::now());
                frames_since += 1;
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
