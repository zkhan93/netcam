//! The tiny control protocol between receivers and the sender.
//!
//! Receivers send a heartbeat to the sender's control port (UDP 5001) every
//! `INTERVAL`, by broadcast or to a named host. The sender streams to each
//! subscriber until it hasn't heard from it for `EXPIRY`. UDP only, so it
//! works on any IP link (home Wi-Fi, Ethernet, Wi-Fi Direct).
//!
//! Messages (ASCII, one per datagram):
//! - `NETCAM/1 SUBSCRIBE`: video, sent from the receiver's RTP socket; video
//!   goes back to the heartbeat's source address.
//! - `NETCAM/1 SUBSCRIBE AUDIO <port>`: microphone; audio goes to the
//!   heartbeat's source IP at `<port>`.
//! - `NETCAM/1 KEYFRAME`: a video receiver lost packets of an H.264 stream
//!   (or just joined) and asks for a keyframe now.
//! - `NETCAM/1 AUDIO L16 <rate> <channels> <ptime_ms>`: the sender's reply to
//!   an audio heartbeat: the format of the audio RTP stream (16-bit big-endian
//!   PCM, RFC 3551 "L16"), so the receiver can set up its microphone.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

pub const HEARTBEAT: &[u8] = b"NETCAM/1 SUBSCRIBE";
pub const DEFAULT_PORT: u16 = 5001;
pub const DEFAULT_AUDIO_PORT: u16 = 5002;
pub const INTERVAL: Duration = Duration::from_secs(1);
pub const EXPIRY: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub rate: u32,
    pub channels: u16,
    pub ptime_ms: u32,
}

impl AudioFormat {
    pub fn frames_per_packet(&self) -> usize {
        (self.rate * self.ptime_ms / 1000) as usize
    }
    pub fn bytes_per_packet(&self) -> usize {
        self.frames_per_packet() * self.channels as usize * 2
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    SubscribeVideo,
    SubscribeAudio { port: u16 },
    Audio(AudioFormat),
    Keyframe,
}

pub fn is_heartbeat(b: &[u8]) -> bool {
    b == HEARTBEAT
}

pub fn parse(b: &[u8]) -> Option<Message> {
    let s = std::str::from_utf8(b).ok()?;
    let mut w = s.split_ascii_whitespace();
    if w.next()? != "NETCAM/1" {
        return None;
    }
    match (w.next()?, w.next()) {
        ("SUBSCRIBE", None) => Some(Message::SubscribeVideo),
        ("KEYFRAME", None) => Some(Message::Keyframe),
        ("SUBSCRIBE", Some("AUDIO")) => Some(Message::SubscribeAudio { port: w.next()?.parse().ok()? }),
        ("AUDIO", Some("L16")) => {
            let rate = w.next()?.parse().ok()?;
            let channels = w.next()?.parse().ok()?;
            let ptime_ms = w.next()?.parse().ok()?;
            if rate == 0 || channels == 0 || ptime_ms == 0 {
                return None;
            }
            Some(Message::Audio(AudioFormat { rate, channels, ptime_ms }))
        }
        _ => None,
    }
}

pub fn encode(m: &Message) -> Vec<u8> {
    match m {
        Message::SubscribeVideo => HEARTBEAT.to_vec(),
        Message::Keyframe => b"NETCAM/1 KEYFRAME".to_vec(),
        Message::SubscribeAudio { port } => format!("NETCAM/1 SUBSCRIBE AUDIO {port}").into_bytes(),
        Message::Audio(f) => format!("NETCAM/1 AUDIO L16 {} {} {}", f.rate, f.channels, f.ptime_ms).into_bytes(),
    }
}

/// Sends a heartbeat to the sender every `INTERVAL`, re-resolving its name now
/// and then (DHCP, a Pi that moves networks). `target` None = broadcast.
pub struct Subscription {
    target: String,
    message: Vec<u8>,
    addr: Option<SocketAddr>,
    resolved_at: Option<Instant>,
    next: Instant,
    warned: bool,
}

impl Subscription {
    /// The socket must have `set_broadcast(true)` when `from` is None.
    pub fn new(from: Option<&str>, message: Message) -> Self {
        let target = match from {
            None => format!("255.255.255.255:{DEFAULT_PORT}"),
            Some(f) if f.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) => f.to_string(),
            Some(f) => format!("{f}:{DEFAULT_PORT}"),
        };
        Self { target, message: encode(&message), addr: None, resolved_at: None, next: Instant::now(), warned: false }
    }

    pub fn tick(&mut self, sock: &UdpSocket) {
        let now = Instant::now();
        if now < self.next {
            return;
        }
        self.next = now + INTERVAL;
        if self.addr.is_none() || self.resolved_at.is_none_or(|t| now - t > Duration::from_secs(30)) {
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
            let _ = sock.send_to(&self.message, a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        for m in [
            Message::SubscribeVideo,
            Message::SubscribeAudio { port: 5002 },
            Message::Keyframe,
            Message::Audio(AudioFormat { rate: 32000, channels: 2, ptime_ms: 2 }),
        ] {
            assert_eq!(parse(&encode(&m)), Some(m));
        }
        assert_eq!(encode(&Message::SubscribeVideo), HEARTBEAT);
    }

    #[test]
    fn rejects_junk() {
        assert_eq!(parse(b"hello"), None);
        assert_eq!(parse(b"NETCAM/1 SUBSCRIBE AUDIO x"), None);
        assert_eq!(parse(b"NETCAM/1 AUDIO L16 0 2 2"), None);
        assert_eq!(parse(&[0xff, 0xfe]), None);
    }

    #[test]
    fn packet_sizes() {
        let f = AudioFormat { rate: 32000, channels: 2, ptime_ms: 2 };
        assert_eq!(f.frames_per_packet(), 64);
        assert_eq!(f.bytes_per_packet(), 256);
    }
}
