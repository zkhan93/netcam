//! Microphone capture for `netcam send`: the camera's own mic (matched by USB
//! serial), any ALSA device, or a test signal. Audio is sent uncompressed at
//! the mic's native rate (16-bit, RFC 3551 L16) in 2 ms packets: no codec
//! delay, no quality loss, ~1-1.5 Mbit/s for a stereo webcam mic.

use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::control::AudioFormat;

pub const PTIME_MS: u32 = 2;

pub trait AudioSource: Send {
    fn format(&self) -> AudioFormat;
    /// Fill `out` with one packet of interleaved S16 little-endian samples
    /// (`format().bytes_per_packet()` bytes), blocking until it's captured.
    fn read_packet(&mut self, out: &mut [u8]) -> Result<()>;
}

/// The sound card that belongs to a USB camera: same `/dev/snd/by-id` prefix
/// (vendor, product, serial) as the camera's `/dev/v4l/by-id` entry.
pub fn match_camera_mic<'a>(camera_by_id: &str, snd_by_id: &'a [String]) -> Option<&'a String> {
    let cam = camera_by_id.rsplit('/').next()?;
    let prefix = cam.strip_suffix("-video-index0").unwrap_or(cam);
    snd_by_id.iter().find(|n| n.rsplit('/').next().is_some_and(|b| b.starts_with(prefix) && b[prefix.len()..].starts_with('-')))
}

/// ALSA device name (`hw:CARD=<id>,DEV=0`) for the microphone of a camera.
#[cfg(target_os = "linux")]
pub fn camera_mic_device(camera_by_id: &str) -> Option<String> {
    let snd: Vec<String> = std::fs::read_dir("/dev/snd/by-id")
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect();
    let link = match_camera_mic(camera_by_id, &snd)?;
    // by-id entries point at controlC<N>; the card's stable id lives in /proc.
    let target = std::fs::read_link(link).ok()?;
    let card: u32 = target.to_string_lossy().rsplit("controlC").next()?.parse().ok()?;
    let id = std::fs::read_to_string(format!("/proc/asound/card{card}/id")).ok()?;
    Some(format!("hw:CARD={},DEV=0", id.trim()))
}

/// Ask ALSA (via `arecord`) for a device's best 16-bit format: the highest
/// rate up to 48 kHz and the most channels up to 8.
pub fn probe_alsa(device: &str) -> Result<(u32, u16)> {
    let out = Command::new("arecord")
        .args(["-D", device, "-f", "S16_LE", "--dump-hw-params", "-d", "1", "-q", "/dev/null"])
        .stdin(Stdio::null())
        .output()
        .context("running arecord (install alsa-utils)")?;
    let text = String::from_utf8_lossy(&out.stderr);
    if text.contains("busy") {
        bail!("{device} is busy (another program is recording from it)");
    }
    let pick = |key: &str, cap: u32| -> Option<u32> {
        let line = text.lines().find(|l| l.starts_with(key))?;
        let v = line.split_once(':')?.1.trim().trim_start_matches(['[', '(']).trim_end_matches([']', ')']);
        let nums: Vec<u32> = v.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        nums.into_iter().filter(|&n| n <= cap).max()
    };
    let rate = pick("RATE", 48000).with_context(|| format!("no usable sample rate on {device}:\n{text}"))?;
    let channels = pick("CHANNELS", 8).with_context(|| format!("no channel count on {device}"))? as u16;
    Ok((rate, channels))
}

/// Captures with `arecord` (part of alsa-utils, on every Raspberry Pi OS):
/// raw S16_LE straight from the hardware device, with a small ALSA buffer.
pub struct Arecord {
    child: Child,
    stdout: ChildStdout,
    format: AudioFormat,
}

impl Arecord {
    pub fn open(device: &str, rate: u32, channels: u16) -> Result<Self> {
        let format = AudioFormat { rate, channels, ptime_ms: PTIME_MS };
        let period = format.frames_per_packet();
        let mut child = Command::new("arecord")
            .args(["-D", device, "-q", "-t", "raw", "-f", "S16_LE"])
            .args(["-r", &rate.to_string(), "-c", &channels.to_string()])
            .arg(format!("--period-size={period}"))
            // A roomy ALSA buffer (32 periods = 64 ms) rides out a busy Pi
            // without overruns; it adds no delay because we read every period
            // as soon as it's ready.
            .arg(format!("--buffer-size={}", period * 32))
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting arecord (install alsa-utils)")?;
        let stdout = child.stdout.take().context("arecord stdout")?;
        Ok(Self { child, stdout, format })
    }
}

impl AudioSource for Arecord {
    fn format(&self) -> AudioFormat {
        self.format
    }
    fn read_packet(&mut self, out: &mut [u8]) -> Result<()> {
        self.stdout.read_exact(out).context("microphone stopped (arecord exited)")
    }
}

impl Drop for Arecord {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A click at every 100 ms of wall-clock time over silence: a receiver on a
/// machine with the same clock can measure end-to-end latency from it.
pub struct ClickTrack {
    format: AudioFormat,
    start_ns: u128,
    start: Instant,
    frames: u64,
}

impl ClickTrack {
    pub fn new(rate: u32, channels: u16) -> Self {
        let start_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Self { format: AudioFormat { rate, channels, ptime_ms: PTIME_MS }, start_ns, start: Instant::now(), frames: 0 }
    }
}

impl AudioSource for ClickTrack {
    fn format(&self) -> AudioFormat {
        self.format
    }
    fn read_packet(&mut self, out: &mut [u8]) -> Result<()> {
        let rate = self.format.rate as u64;
        let due = self.start + Duration::from_nanos(self.frames * 1_000_000_000 / rate);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let ch = self.format.channels as usize;
        for (i, frame) in out.chunks_exact_mut(2 * ch).enumerate() {
            let t = self.start_ns + ((self.frames + i as u64) * 1_000_000_000 / rate) as u128;
            let v: i16 = if t % 100_000_000 < 1_000_000 { 30000 } else { 0 };
            for s in frame.chunks_exact_mut(2) {
                s.copy_from_slice(&v.to_le_bytes());
            }
        }
        self.frames += self.format.frames_per_packet() as u64;
        Ok(())
    }
}

/// One RTP packet (payload type 96, L16 big-endian) from little-endian samples.
pub fn rtp_l16(seq: u16, timestamp: u32, ssrc: u32, marker: bool, le: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&[0x80, 96 | if marker { 0x80 } else { 0 }]);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&timestamp.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    for s in le.chunks_exact(2) {
        out.extend_from_slice(&[s[1], s[0]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_cameras_own_mic() {
        let snd = vec![
            "/dev/snd/by-id/usb-KTMicro_KT_USB_Audio_2021-07-19-0000-0000-0000--00".to_string(),
            "/dev/snd/by-id/usb-046d_HD_Pro_Webcam_C920_E227792F-02".to_string(),
        ];
        let cam = "/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920_E227792F-video-index0";
        assert_eq!(match_camera_mic(cam, &snd), Some(&snd[1]));
        // a different serial must not match
        let other = "/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920_FFFFFFFF-video-index0";
        assert_eq!(match_camera_mic(other, &snd), None);
    }

    #[test]
    fn rtp_l16_swaps_to_big_endian() {
        let mut out = Vec::new();
        rtp_l16(7, 640, 1, true, &[0x34, 0x12, 0xff, 0x00], &mut out);
        assert_eq!(out[1], 0x80 | 96);
        assert_eq!(&out[12..], &[0x12, 0x34, 0x00, 0xff]);
    }

    #[test]
    fn click_track_clicks_ten_times_a_second() {
        let mut c = ClickTrack::new(32000, 1);
        let mut buf = vec![0u8; c.format().bytes_per_packet()];
        let mut clicks = 0;
        let mut prev = 0i16;
        for _ in 0..(500 + 1) {
            // 1 s of 2 ms packets (sleeping in real time)
            c.read_packet(&mut buf).unwrap();
            for s in buf.chunks_exact(2) {
                let v = i16::from_le_bytes([s[0], s[1]]);
                if v > 0 && prev == 0 {
                    clicks += 1;
                }
                prev = v;
            }
        }
        assert!((9..=11).contains(&clicks), "{clicks} clicks");
    }
}
