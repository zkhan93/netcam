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
pub type EncoderFactory = dyn FnMut() -> Result<Box<dyn crate::encode::VideoEncoder>> + Send;

/// How video goes on the wire.
pub enum Codec {
    /// The camera's own JPEGs as RTP/JPEG (no re-encode; ~80 Mbit/s at 720p).
    Mjpeg,
    /// Re-encoded to H.264 (RTP payload 97), at a fraction of the bitrate.
    H264(Box<EncoderFactory>),
}
pub type AudioFactory = dyn FnMut() -> Result<Box<dyn AudioSource>> + Send;

#[derive(Default)]
struct Subs {
    video: HashMap<SocketAddr, Instant>,
    audio: HashMap<SocketAddr, Instant>,
    audio_format: Option<AudioFormat>,
    /// A video receiver joined or asked for a keyframe (H.264).
    keyframe_wanted: bool,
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
                        s.keyframe_wanted = true; // so it gets a picture at once
                    }
                }
                Some(Message::Keyframe) => s.keyframe_wanted = true,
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

pub fn run(cfg: &Config, video: Option<(Box<SourceFactory>, Codec)>, audio: Option<Box<AudioFactory>>) -> Result<()> {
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
        Some((open, codec)) => video_loop(cfg, &sock, &hub, open, codec),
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

fn video_loop(cfg: &Config, sock: &UdpSocket, hub: &Hub, mut open: Box<SourceFactory>, mut codec: Codec) -> Result<()> {
    let mut pay = Packetizer::new(ssrc(), cfg.mtu);
    let mut pay264 = crate::h264::Packetizer::new(ssrc() ^ 0x0f0f_0f0f, cfg.mtu);
    let mut last_key_request = Instant::now() - Duration::from_secs(1);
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

        // The encoder (H.264) lives as long as the camera is open, so the
        // hardware is free while nobody watches.
        let mut encoder = match &mut codec {
            Codec::Mjpeg => None,
            Codec::H264(make) => match make() {
                Ok(e) => {
                    eprintln!("netcam: encoder: {}", e.describe());
                    Some(e)
                }
                Err(e) => {
                    eprintln!("netcam: cannot start the H.264 encoder: {e:#}; retrying in 5 s");
                    drop(src);
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            },
        };
        let (mut frames, mut bytes, mut bad, mut send_errors) = (0u64, 0u64, 0u64, 0u64);
        let mut encode_time = Duration::ZERO;
        let mut send_cpu = Duration::ZERO;
        let (mut stale, mut send_time, mut send_max, mut age_sum, mut age_max) =
            (0u64, Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut damaged = 0u64;
        let mut stats_at = Instant::now() + Duration::from_secs(10);
        let mut first = true;
        let mut in_flight: std::collections::VecDeque<(Instant, Duration)> = Default::default();
        let mut origins: Vec<(Instant, Duration)> = Vec::new();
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
            stale += cap.stale_dropped as u64;
            damaged += cap.damaged_dropped as u64;
            // 90 kHz RTP clock from the capture time.
            let ts_of = |at: Instant| ((at - start).as_micros() * 9 / 100) as u32;
            let ts = ts_of(cap.at);
            // The frame whose packets go out now: with a pipelined encoder
            // that is an earlier capture than `cap`.
            origins.clear();
            let mut send = |pkt: &[u8]| {
                for to in &targets {
                    if crate::net::send_with_tos(sock, pkt, *to, crate::net::TOS_VIDEO).is_err() {
                        send_errors += 1;
                    }
                }
            };
            let t0;
            let cpu0;
            let payload_bytes;
            if let Some(enc) = encoder.as_mut() {
                let want_key = std::mem::take(&mut hub.lock().unwrap().keyframe_wanted);
                if want_key && last_key_request.elapsed() > Duration::from_millis(300) {
                    enc.force_keyframe();
                    last_key_request = Instant::now();
                }
                let te = Instant::now();
                in_flight.push_back((cap.at, cap.queued));
                let out = match enc.encode(&frame) {
                    Ok(o) => o,
                    Err(e) => {
                        in_flight.clear(); // can't tell which frame failed
                        bad += 1;
                        if cfg.verbose || bad == 1 {
                            eprintln!("netcam: encode failed: {e:#}");
                        }
                        continue;
                    }
                };
                encode_time += te.elapsed();
                if out.is_empty() {
                    continue; // the encoder pipeline is still filling
                }
                if first {
                    first = false;
                    eprintln!("netcam: streaming H.264 (first access unit {} KB)", out[0].au.len() / 1024);
                }
                t0 = Instant::now();
                cpu0 = thread_cpu();
                payload_bytes = out.iter().map(|e| e.au.len()).sum::<usize>();
                for e in &out {
                    // Encoders emit frames in order, one per input frame.
                    let origin = in_flight.pop_front().unwrap_or((cap.at, cap.queued));
                    origins.push(origin);
                    pay264.packetize(&e.au, ts_of(origin.0), &mut send);
                }
                if in_flight.len() > 16 {
                    in_flight.clear(); // lost track (dropped frames); start over
                }
            } else {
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
                t0 = Instant::now();
                cpu0 = thread_cpu();
                payload_bytes = info.scan.len();
                pay.packetize(&info, ts, &mut send);
            }
            // How long sending took (all receivers), and how old the frame
            // was when its last packet left: the sender's share of latency.
            let sent = Instant::now();
            send_cpu += thread_cpu().saturating_sub(cpu0);
            send_time += sent - t0;
            send_max = send_max.max(sent - t0);
            if origins.is_empty() {
                origins.push((cap.at, cap.queued)); // MJPEG: the frame just captured
            }
            for &(at, queued) in &origins {
                let age = (sent - at) + queued; // capture -> last packet sent
                age_sum += age;
                age_max = age_max.max(age);
            }
            frames += origins.len() as u64;
            bytes += payload_bytes as u64;

            let now = Instant::now();
            if now >= stats_at {
                let n = frames.max(1) as u32;
                eprintln!(
                    "netcam: {:.1} fps, {:.1} Mbit/s per receiver, {} receivers | encode {:.1} ms/frame, send {:.1} ms/frame (max {:.0}, CPU {:.1}), \
                     capture-to-sent {:.1} ms (max {:.0}), {} stale frames dropped, {} damaged by the camera link, {} bad, {} send errors",
                    frames as f64 / 10.0,
                    bytes as f64 * 8.0 / 10.0 / 1e6,
                    targets.len(),
                    (encode_time / n).as_secs_f64() * 1e3,
                    (send_time / n).as_secs_f64() * 1e3,
                    send_max.as_secs_f64() * 1e3,
                    (send_cpu / n).as_secs_f64() * 1e3,
                    (age_sum / n).as_secs_f64() * 1e3,
                    age_max.as_secs_f64() * 1e3,
                    stale,
                    damaged,
                    bad,
                    send_errors
                );
                (frames, bytes, stale, damaged, encode_time, send_cpu) = (0, 0, 0, 0, Duration::ZERO, Duration::ZERO);
                (send_time, send_max, age_sum, age_max) = (Duration::ZERO, Duration::ZERO, Duration::ZERO, Duration::ZERO);
                stats_at = now + Duration::from_secs(10);
            }
        }
        drop(src);
    }
}

/// CPU time this thread has used. Send time minus send CPU is time spent
/// waiting (for a free core on a busy Pi, or a full socket buffer).
fn thread_cpu() -> Duration {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
