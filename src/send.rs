//! `netcam send`: camera JPEG frames and microphone audio -> RTP -> UDP.
//! No decode or re-encode of camera frames; audio is uncompressed.
//!
//! Receivers subscribe with heartbeats to the control port (UDP 5001; see
//! `control.rs`). Video and audio have separate subscriber lists, and each
//! device is open only while someone subscribes to it (camera LED off, mic
//! closed, no Wi-Fi traffic otherwise). `--to` adds always-on video receivers.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::audio::{self, AudioSource};
use crate::capture::FrameSource;
use crate::control::{self, AudioFormat, Message};
use crate::rtpjpeg_pay::{Packetizer, parse};

pub struct Config {
    /// Always-on video receivers, in addition to subscribers.
    pub to: Vec<SocketAddr>,
    pub control_port: u16,
    pub mtu: usize,
    pub verbose: bool,
}

pub type SourceFactory = dyn FnMut() -> Result<Box<dyn FrameSource>> + Send;
pub type AudioFactory = dyn FnMut() -> Result<Box<dyn AudioSource>> + Send;

#[derive(Default)]
struct Subs {
    video: HashMap<SocketAddr, Instant>,
    audio: HashMap<SocketAddr, Instant>,
    audio_format: Option<AudioFormat>,
}

type Hub = Arc<Mutex<Subs>>;

fn ssrc() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    std::process::id().wrapping_mul(2654435761) ^ nanos
}

/// Reads heartbeats, keeps both subscriber lists fresh, answers audio
/// subscribers with the audio format.
fn control_loop(sock: Arc<UdpSocket>, hub: Hub, audio_enabled: bool) {
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0u8; 128];
    loop {
        let got = sock.recv_from(&mut buf);
        let mut guard = hub.lock().unwrap();
        let s = &mut *guard;
        if let Ok((n, from)) = got {
            match control::parse(&buf[..n]) {
                Some(Message::SubscribeVideo) => {
                    if s.video.insert(from, Instant::now()).is_none() {
                        eprintln!("netcam: video receiver {from} subscribed");
                    }
                }
                Some(Message::SubscribeAudio { port }) if audio_enabled => {
                    let to = SocketAddr::new(from.ip(), port);
                    if s.audio.insert(to, Instant::now()).is_none() {
                        eprintln!("netcam: audio receiver {to} subscribed");
                    }
                    if let Some(f) = s.audio_format {
                        let _ = sock.send_to(&control::encode(&Message::Audio(f)), from);
                    }
                }
                _ => {}
            }
        }
        for (kind, map) in [("video", &mut s.video), ("audio", &mut s.audio)] {
            map.retain(|a, t| {
                let keep = t.elapsed() < control::EXPIRY;
                if !keep {
                    eprintln!("netcam: {kind} receiver {a} left");
                }
                keep
            });
        }
    }
}

pub fn run(cfg: &Config, video: Option<Box<SourceFactory>>, audio: Option<Box<AudioFactory>>) -> Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", cfg.control_port))
        .with_context(|| format!("binding control port {}", cfg.control_port))?;
    let _ = socket2::SockRef::from(&sock).set_send_buffer_size(4 << 20);
    let sock = Arc::new(sock);
    let hub: Hub = Arc::default();

    eprintln!(
        "netcam: waiting for receivers on UDP {} (video: {}, audio: {}){}",
        cfg.control_port,
        if video.is_some() { "yes" } else { "no" },
        if audio.is_some() { "yes" } else { "no" },
        if cfg.to.is_empty() { String::new() } else { format!(", always sending video to {:?}", cfg.to) }
    );

    {
        let (sock, hub, a) = (sock.clone(), hub.clone(), audio.is_some());
        std::thread::Builder::new().name("control".into()).spawn(move || control_loop(sock, hub, a))?;
    }
    let audio_thread = match audio {
        Some(open) => {
            let (sock, hub) = (sock.clone(), hub.clone());
            Some(std::thread::Builder::new().name("audio".into()).spawn(move || audio_loop(sock, hub, open))?)
        }
        None => None,
    };
    match video {
        Some(open) => video_loop(cfg, &sock, &hub, open),
        None => {
            if let Some(t) = audio_thread {
                let _ = t.join();
            }
            Ok(())
        }
    }
}

fn audio_loop(sock: Arc<UdpSocket>, hub: Hub, mut open: Box<AudioFactory>) {
    let mut seq: u16 = 0;
    let mut ts: u32 = 0;
    let id = ssrc() ^ 0x5a5a_5a5a;
    let mut pkt = Vec::with_capacity(1600);
    let mut targets: Vec<SocketAddr> = Vec::new();
    loop {
        while hub.lock().unwrap().audio.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut src = match open() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("netcam: cannot open microphone: {e:#}; retrying in 5 s");
                std::thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        let f = src.format();
        eprintln!("netcam: microphone on: L16 {} Hz, {} ch, {} ms packets", f.rate, f.channels, f.ptime_ms);
        // Receivers learn the format from the reply to their next heartbeat.
        hub.lock().unwrap().audio_format = Some(f);
        let mut buf = vec![0u8; f.bytes_per_packet()];
        let mut first = true;
        let (mut packets, mut stats_at) = (0u64, Instant::now() + Duration::from_secs(10));
        loop {
            if let Err(e) = src.read_packet(&mut buf) {
                eprintln!("netcam: {e:#}");
                std::thread::sleep(Duration::from_secs(1));
                break;
            }
            {
                let s = hub.lock().unwrap();
                if s.audio.is_empty() {
                    eprintln!("netcam: no audio receivers left, microphone off");
                    break;
                }
                targets.clear();
                targets.extend(s.audio.keys().copied());
            }
            audio::rtp_l16(seq, ts, id, first, &buf, &mut pkt);
            first = false;
            seq = seq.wrapping_add(1);
            ts = ts.wrapping_add(f.frames_per_packet() as u32);
            for t in &targets {
                let _ = crate::net::send_with_tos(&sock, &pkt, *t, crate::net::TOS_VOICE);
            }
            packets += 1;
            if Instant::now() >= stats_at {
                eprintln!(
                    "netcam: audio {:.0} packets/s, {:.2} Mbit/s per receiver, {} receivers",
                    packets as f64 / 10.0,
                    packets as f64 * pkt.len() as f64 * 8.0 / 10.0 / 1e6,
                    targets.len()
                );
                packets = 0;
                stats_at = Instant::now() + Duration::from_secs(10);
            }
        }
        drop(src);
    }
}

fn video_loop(cfg: &Config, sock: &UdpSocket, hub: &Hub, mut open: Box<SourceFactory>) -> Result<()> {
    let mut pay = Packetizer::new(ssrc(), cfg.mtu);
    let start = Instant::now();
    let mut frame = Vec::with_capacity(512 * 1024);
    let mut targets: Vec<SocketAddr> = Vec::new();

    loop {
        // Idle: camera closed until someone wants the picture.
        while cfg.to.is_empty() && hub.lock().unwrap().video.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut src = match open() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("netcam: cannot open camera: {e:#}; retrying in 2 s");
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };

        let (mut frames, mut bytes, mut bad, mut send_errors) = (0u64, 0u64, 0u64, 0u64);
        let (mut stale, mut send_time, mut send_max, mut age_sum, mut age_max) =
            (0u64, Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut stats_at = Instant::now() + Duration::from_secs(10);
        let mut first = true;
        loop {
            {
                let s = hub.lock().unwrap();
                if cfg.to.is_empty() && s.video.is_empty() {
                    eprintln!("netcam: no video receivers left, camera off");
                    break;
                }
                targets.clear();
                targets.extend(cfg.to.iter().copied());
                targets.extend(s.video.keys().copied());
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
            let t0 = Instant::now();
            pay.packetize(&info, ts, |pkt| {
                for to in &targets {
                    if crate::net::send_with_tos(sock, pkt, *to, crate::net::TOS_VIDEO).is_err() {
                        send_errors += 1;
                    }
                }
            });
            // How long sending took (all receivers), and how old the frame
            // was when its last packet left: the sender's share of latency.
            let sent = Instant::now();
            send_time += sent - t0;
            send_max = send_max.max(sent - t0);
            let age = (sent - cap.at) + cap.queued; // capture -> last packet sent
            age_sum += age;
            age_max = age_max.max(age);
            stale += cap.stale_dropped as u64;
            frames += 1;
            bytes += info.scan.len() as u64;

            let now = Instant::now();
            if now >= stats_at {
                let n = frames.max(1) as u32;
                eprintln!(
                    "netcam: {:.1} fps, {:.1} Mbit/s per receiver, {} receivers | send {:.1} ms/frame (max {:.0}), \
                     capture-to-sent {:.1} ms (max {:.0}), {} stale frames dropped, {} bad, {} send errors",
                    frames as f64 / 10.0,
                    bytes as f64 * 8.0 / 10.0 / 1e6,
                    targets.len(),
                    (send_time / n).as_secs_f64() * 1e3,
                    send_max.as_secs_f64() * 1e3,
                    (age_sum / n).as_secs_f64() * 1e3,
                    age_max.as_secs_f64() * 1e3,
                    stale,
                    bad,
                    send_errors
                );
                (frames, bytes, stale) = (0, 0, 0);
                (send_time, send_max, age_sum, age_max) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
                stats_at = now + Duration::from_secs(10);
            }
        }
        drop(src);
    }
}
