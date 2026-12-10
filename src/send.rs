//! Send loop: camera (or test pattern) JPEG frames -> RTP/JPEG -> UDP.
//! No decode or re-encode of camera frames.
//!
//! Receivers subscribe by sending a heartbeat to the sender's control port
//! (UDP 5001) every second; the sender streams to every receiver heard from in
//! the last few seconds, from that same port. With nobody subscribed the camera
//! is closed (LED off, no Wi-Fi traffic). `--to` adds always-on receivers.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::capture::FrameSource;
use crate::control;
use crate::rtpjpeg_pay::{Packetizer, parse};

pub struct Config {
    /// Always-on receivers, in addition to subscribers.
    pub to: Vec<SocketAddr>,
    pub control_port: u16,
    pub mtu: usize,
    pub verbose: bool,
}

pub type SourceFactory<'a> = dyn FnMut() -> Result<Box<dyn FrameSource>> + 'a;

struct Subscribers {
    seen: HashMap<SocketAddr, Instant>,
}

impl Subscribers {
    /// Read every pending heartbeat without blocking. The socket itself stays
    /// blocking so RTP sends wait for buffer space instead of failing.
    fn drain(&mut self, sock: &UdpSocket) {
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 64];
        let s = socket2::SockRef::from(sock);
        while let Ok((n, from)) = s.recv_from_with_flags(&mut buf, libc::MSG_DONTWAIT) {
            let Some(from) = from.as_socket() else { continue };
            // SAFETY: recv initialised the first n bytes.
            let msg = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
            if control::is_heartbeat(msg) && self.seen.insert(from, Instant::now()).is_none() {
                eprintln!("netcam: receiver {from} subscribed");
            }
        }
        let before: Vec<SocketAddr> = self.seen.keys().copied().collect();
        self.seen.retain(|_, t| t.elapsed() < control::EXPIRY);
        for a in before {
            if !self.seen.contains_key(&a) {
                eprintln!("netcam: receiver {a} left");
            }
        }
    }
}

pub fn run(cfg: &Config, open_source: &mut SourceFactory) -> Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", cfg.control_port))
        .with_context(|| format!("binding control port {}", cfg.control_port))?;
    let _ = socket2::SockRef::from(&sock).set_send_buffer_size(4 << 20);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let mut pay = Packetizer::new(std::process::id().wrapping_mul(2654435761) ^ nanos, cfg.mtu);
    let start = Instant::now();
    let mut subs = Subscribers { seen: HashMap::new() };
    let mut frame = Vec::with_capacity(512 * 1024);

    eprintln!(
        "netcam: waiting for receivers on UDP {}{}",
        cfg.control_port,
        if cfg.to.is_empty() { String::new() } else { format!(", always sending to {:?}", cfg.to) }
    );

    loop {
        // Idle: camera closed until someone wants the picture.
        while cfg.to.is_empty() && subs.seen.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
            subs.drain(&sock);
        }

        let mut src = match open_source() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("netcam: cannot open source: {e:#}; retrying in 2 s");
                std::thread::sleep(Duration::from_secs(2));
                subs.drain(&sock);
                continue;
            }
        };

        let (mut frames, mut bytes, mut bad, mut send_errors) = (0u64, 0u64, 0u64, 0u64);
        let mut stats_at = Instant::now() + Duration::from_secs(10);
        let mut first = true;
        loop {
            subs.drain(&sock);
            if cfg.to.is_empty() && subs.seen.is_empty() {
                eprintln!("netcam: no receivers left, camera off");
                break;
            }
            let cap = match src.next_frame(&mut frame) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("netcam: camera error: {e:#}; reopening");
                    std::thread::sleep(Duration::from_secs(1));
                    break;
                }
            };
            let info = match parse(&frame) {
                Ok(i) => i,
                Err(e) => {
                    bad += 1;
                    if cfg.verbose || bad == 1 {
                        eprintln!("netcam: skipping frame: {e}");
                    }
                    continue;
                }
            };
            if first {
                first = false;
                let kind = if info.kind & 63 == 0 { "4:2:2" } else { "4:2:0" };
                eprintln!(
                    "netcam: streaming {}x{} JPEG {kind} (first frame {} KB)",
                    info.width,
                    info.height,
                    info.scan.len() / 1024
                );
            }
            // 90 kHz RTP clock from the capture time.
            let ts = ((cap.at - start).as_micros() * 9 / 100) as u32;
            pay.packetize(&info, ts, |pkt| {
                for to in cfg.to.iter().chain(subs.seen.keys()) {
                    if sock.send_to(pkt, to).is_err() {
                        send_errors += 1;
                    }
                }
            });
            frames += 1;
            bytes += info.scan.len() as u64;

            let now = Instant::now();
            if now >= stats_at {
                eprintln!(
                    "netcam: {:.1} fps, {:.1} Mbit/s per receiver, {} receivers, {} frames skipped, {} send errors",
                    frames as f64 / 10.0,
                    bytes as f64 * 8.0 / 10.0 / 1e6,
                    cfg.to.len() + subs.seen.len(),
                    bad,
                    send_errors
                );
                (frames, bytes) = (0, 0);
                stats_at = now + Duration::from_secs(10);
            }
        }
        drop(src);
    }
}
