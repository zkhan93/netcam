//! Network microphone receiver for platforms without PipeWire: the macOS
//! Core Audio plug-in pulls audio from here (through the C API in `ffi.rs`).
//!
//! - A network thread subscribes to the sender (`control.rs`), receives RTP L16
//!   and pushes float samples into a lock-free single-producer/single-consumer
//!   ring. Short packet gaps are filled with silence so timing stays exact.
//! - The audio thread calls [`Reader::read`] for exactly the frames it needs, at
//!   the device rate (48 kHz stereo). It never blocks or allocates. A 16-tap
//!   windowed-sinc resampler converts from the sender's rate, and a slow
//!   controller nudges the ratio (at most ±0.5%) to hold the buffer at the
//!   target latency. That cancels drift between the sender's clock and this
//!   machine's audio clock, the job PipeWire's RTP module does on Linux.
//! - The target adapts to the link: the network thread measures how late
//!   packets arrive (worst lateness over the last ~3 s), and the reader keeps
//!   at least that much buffered. After an underrun it re-primes to the new,
//!   larger target at once; when the link calms down the drift controller
//!   brings the buffer back down slowly. So latency stays as low as the link
//!   allows, and a busy Wi-Fi doesn't turn into constant dropouts.

use std::cell::UnsafeCell;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::control::{self, Message, Subscription};

pub const OUT_CHANNELS: usize = 2;

/// Lock-free SPSC ring of interleaved stereo f32 frames.
pub struct Ring {
    buf: Box<[UnsafeCell<f32>]>,
    cap: usize, // in samples, power of two
    head: AtomicUsize, // samples written (producer)
    tail: AtomicUsize, // samples read (consumer)
}

// SAFETY: one producer writes slots in [tail+cap ..) and one consumer reads
// [tail .. head); the atomics order the hand-over.
unsafe impl Sync for Ring {}

impl Ring {
    pub fn new(frames: usize) -> Self {
        let cap = (frames * OUT_CHANNELS).next_power_of_two();
        Self {
            buf: (0..cap).map(|_| UnsafeCell::new(0.0)).collect(),
            cap,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }
    pub fn frames_available(&self) -> usize {
        (self.head.load(Ordering::Acquire) - self.tail.load(Ordering::Acquire)) / OUT_CHANNELS
    }
    /// Producer: append one frame; false (dropped) if full.
    pub fn push(&self, frame: [f32; OUT_CHANNELS]) -> bool {
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        if h - t + OUT_CHANNELS > self.cap {
            return false;
        }
        for (i, s) in frame.iter().enumerate() {
            unsafe { *self.buf[(h + i) & (self.cap - 1)].get() = *s };
        }
        self.head.store(h + OUT_CHANNELS, Ordering::Release);
        true
    }
    /// Consumer: take one frame.
    pub fn pop(&self) -> Option<[f32; OUT_CHANNELS]> {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if h - t < OUT_CHANNELS {
            return None;
        }
        let mut f = [0.0; OUT_CHANNELS];
        for (i, s) in f.iter_mut().enumerate() {
            *s = unsafe { *self.buf[(t + i) & (self.cap - 1)].get() };
        }
        self.tail.store(t + OUT_CHANNELS, Ordering::Release);
        Some(f)
    }
    /// Consumer: drop `n` frames.
    pub fn skip(&self, n: usize) {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        let n = (n * OUT_CHANNELS).min(h - t);
        self.tail.store(t + n, Ordering::Release);
    }
}

/// State shared by the network thread and the reader.
pub struct Shared {
    pub ring: Ring,
    /// Sender's sample rate; 0 until known.
    pub src_rate: AtomicU32,
    /// Bumped when the stream restarts or changes format (reader resets).
    pub generation: AtomicU32,
    pub active: AtomicBool,
    pub stop: AtomicBool,
    pub lost_packets: AtomicU64,
    pub underruns: AtomicU64,
    pub packets: AtomicU64,
    /// Worst packet lateness over the last few seconds, in microseconds.
    pub jitter_us: AtomicU32,
    /// What the reader has buffered (smoothed), in microseconds.
    pub buffered_us: AtomicU32,
}

const TAPS: usize = 16;
const HALF: usize = TAPS / 2;
const PHASES: usize = 256;

/// Windowed-sinc interpolation table: row p is the 16 taps for fractional
/// position p/PHASES, normalised to unit DC gain.
fn build_table(cutoff: f64) -> Vec<[f32; TAPS]> {
    let mut t = Vec::with_capacity(PHASES + 1);
    for p in 0..=PHASES {
        let frac = p as f64 / PHASES as f64;
        let mut row = [0f64; TAPS];
        for (k, r) in row.iter_mut().enumerate() {
            // source sample index (i + k - (HALF-1)) relative to position i + frac
            let d = k as f64 - (HALF as f64 - 1.0) - frac;
            let x = cutoff * d;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            // Blackman window over [-HALF, HALF]
            let w = 0.42 + 0.5 * (std::f64::consts::PI * d / HALF as f64).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * d / HALF as f64).cos();
            *r = if d.abs() >= HALF as f64 { 0.0 } else { sinc * w };
        }
        let sum: f64 = row.iter().sum();
        let mut out = [0f32; TAPS];
        for (o, r) in out.iter_mut().zip(row) {
            *o = (r / sum) as f32;
        }
        t.push(out);
    }
    t
}

/// The audio-thread side. Not thread-safe: one reader only.
pub struct Reader {
    shared: Arc<Shared>,
    out_rate: u32,
    latency_ms: u32,
    hist: Vec<[f32; OUT_CHANNELS]>, // source frames, fixed capacity
    pos: f64,                       // read position in `hist`
    table: Vec<[f32; TAPS]>,
    table_for: u32, // src rate the table was built for
    generation: u32,
    priming: bool,
    fill_avg: f64,
}

const HIST_CAP: usize = 4096;

impl Reader {
    pub fn new(shared: Arc<Shared>, out_rate: u32, latency_ms: u32) -> Self {
        let mut hist = Vec::with_capacity(HIST_CAP);
        hist.resize(HALF, [0.0; OUT_CHANNELS]);
        Self {
            shared,
            out_rate,
            latency_ms,
            hist,
            pos: (HALF - 1) as f64,
            table: build_table(0.9),
            table_for: 0,
            generation: u32::MAX,
            priming: true,
            fill_avg: 0.0,
        }
    }

    fn reset(&mut self) {
        self.hist.clear();
        self.hist.resize(HALF, [0.0; OUT_CHANNELS]);
        self.pos = (HALF - 1) as f64;
        self.priming = true;
    }

    /// Fill `out` (interleaved stereo) with `out.len()/2` frames. Returns how
    /// many frames carried received audio (the rest is silence).
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = out.len() / OUT_CHANNELS;
        let src_rate = self.shared.src_rate.load(Ordering::Acquire);
        let generation = self.shared.generation.load(Ordering::Acquire);
        if generation != self.generation {
            self.generation = generation;
            self.reset();
        }
        if src_rate == 0 {
            out.fill(0.0);
            return 0;
        }
        if self.table_for != src_rate {
            // Low-pass at 90% of the lower Nyquist. Rare (format change), so
            // the allocation here is acceptable.
            let cutoff = 0.9 * (self.out_rate as f64 / src_rate as f64).min(1.0);
            self.table = build_table(cutoff);
            self.table_for = src_rate;
        }
        let ring = &self.shared.ring;
        // At least the configured latency, and at least the link's recent
        // worst lateness plus 2 ms; never more than 150 ms.
        let jitter_us = self.shared.jitter_us.load(Ordering::Relaxed) as u64;
        let target_us = (self.latency_ms as u64 * 1000).max(jitter_us + 2000).min(150_000);
        let target = ((target_us * src_rate as u64 / 1_000_000) as usize).max(1);
        let avail = ring.frames_available();

        if self.priming {
            if avail < target {
                out.fill(0.0);
                return 0;
            }
            ring.skip(avail - target);
            self.priming = false;
            self.fill_avg = target as f64;
        }

        // Drift control: hold the buffered amount at the target.
        let buffered = ring.frames_available() as f64 + (self.hist.len() as f64 - self.pos - HALF as f64);
        self.fill_avg += 0.02 * (buffered - self.fill_avg);
        let slack = (src_rate / 100) as f64; // 10 ms
        if self.fill_avg > 2.0 * target as f64 + slack {
            // Sustained excess (a burst after a stall): drop it now instead of
            // carrying the extra delay for seconds.
            let excess = (self.fill_avg - target as f64) as usize;
            ring.skip(excess);
            self.fill_avg -= excess as f64;
        }
        self.shared
            .buffered_us
            .store((self.fill_avg * 1e6 / src_rate as f64) as u32, Ordering::Relaxed);
        let err = (self.fill_avg - target as f64) / target as f64;
        // Up to ±1% speed (inaudible on speech) to drain or refill gently.
        let adj = (0.005 * err).clamp(-0.01, 0.01);
        let step = src_rate as f64 / self.out_rate as f64 * (1.0 + adj);

        let mut real = 0;
        for f in 0..frames {
            let i = self.pos as usize;
            while self.hist.len() <= i + HALF {
                match ring.pop() {
                    Some(fr) => self.hist.push(fr),
                    None => {
                        // Underrun: silence for the rest, re-prime.
                        self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                        out[f * OUT_CHANNELS..].fill(0.0);
                        self.reset();
                        return real;
                    }
                }
            }
            let frac = self.pos - i as f64;
            let pf = frac * PHASES as f64;
            let p = pf as usize;
            let mix = (pf - p as f64) as f32;
            let (a, b) = (&self.table[p], &self.table[p + 1]);
            let base = i + 1 - HALF; // first tap's index
            for c in 0..OUT_CHANNELS {
                let mut acc = 0f32;
                for k in 0..TAPS {
                    let h = a[k] + (b[k] - a[k]) * mix;
                    acc += self.hist[base + k][c] * h;
                }
                out[f * OUT_CHANNELS + c] = acc;
            }
            self.pos += step;
            real += 1;
        }
        // Drop history we no longer need (keep HALF frames of context).
        let used = (self.pos as usize).saturating_sub(HALF);
        if used > HIST_CAP / 2 {
            self.hist.drain(..used);
            self.pos -= used as f64;
        }
        real
    }
}

pub struct Config {
    pub listen: SocketAddr,
    pub from: Option<String>,
    /// Keep subscribed this long after the device stops (quick restarts).
    pub linger: Duration,
}

/// Network thread: subscribe while active (+ linger), receive, fill the ring.
pub fn spawn_network(cfg: Config, shared: Arc<Shared>) -> Result<JoinHandle<()>> {
    let sock = crate::recv::bind(cfg.listen)?;
    if cfg.from.is_none() {
        sock.set_broadcast(true)?;
    }
    sock.set_read_timeout(Some(Duration::from_millis(50)))?;
    let port = sock.local_addr()?.port();
    Ok(std::thread::Builder::new().name("netcam-audio".into()).spawn(move || {
        let mut sub = Subscription::new(cfg.from.as_deref(), Message::SubscribeAudio { port });
        let mut buf = vec![0u8; 2048];
        let mut channels = 0u16;
        let mut next_seq: Option<u16> = None;
        let mut last_active = Instant::now() - cfg.linger;
        let mut sender: Option<std::net::IpAddr> = None;
        let mut lateness = Lateness::default();
        let epoch = Instant::now();
        while !shared.stop.load(Ordering::Relaxed) {
            if shared.active.load(Ordering::Relaxed) {
                last_active = Instant::now();
            }
            if last_active.elapsed() < cfg.linger || shared.active.load(Ordering::Relaxed) {
                sub.tick(&sock);
            }
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            let pkt = &buf[..n];
            if n >= 12 && pkt[0] >> 6 == 2 {
                if pkt[1] & 0x7f != 96 || channels == 0 || sender.is_some_and(|s| s != from.ip()) {
                    continue;
                }
                let Some((hdr, payload)) = crate::rtp::parse(pkt) else { continue };
                shared.packets.fetch_add(1, Ordering::Relaxed);
                let ch = channels as usize;
                let frames = payload.len() / (2 * ch);
                if let Some(want) = next_seq {
                    let gap = hdr.sequence.wrapping_sub(want);
                    if gap != 0 && gap < 50 {
                        // keep time: silence for the lost packets
                        shared.lost_packets.fetch_add(gap as u64, Ordering::Relaxed);
                        for _ in 0..gap as usize * frames {
                            shared.ring.push([0.0; OUT_CHANNELS]);
                        }
                    }
                }
                next_seq = Some(hdr.sequence.wrapping_add(1));
                let rate = shared.src_rate.load(Ordering::Relaxed);
                if rate > 0 {
                    let j = lateness.update(epoch.elapsed().as_micros() as i64, hdr.timestamp, rate);
                    shared.jitter_us.store(j, Ordering::Relaxed);
                }
                for fr in payload.chunks_exact(2 * ch) {
                    let s = |i: usize| i16::from_be_bytes([fr[2 * i], fr[2 * i + 1]]) as f32 / 32768.0;
                    let frame = if ch == 1 { [s(0), s(0)] } else { [s(0), s(1)] };
                    shared.ring.push(frame);
                }
            } else if let Some(Message::Audio(f)) = control::parse(pkt) {
                sender = Some(from.ip());
                if shared.src_rate.load(Ordering::Relaxed) != f.rate || channels != f.channels {
                    channels = f.channels;
                    shared.src_rate.store(f.rate, Ordering::Release);
                    lateness = Lateness::default();
                    shared.generation.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
    })?)
}

/// Packet lateness tracker: transit = arrival time - RTP media time. The
/// earliest transit in a window is the "on time" baseline; lateness is how
/// far each packet trails it. Returns the worst lateness over ~3 s (µs).
#[derive(Default)]
pub struct Lateness {
    ext_ts: Option<(u32, i64)>, // last raw ts, extended ts
    window: std::collections::VecDeque<(i64, i64)>, // (arrival µs, transit µs)
}

impl Lateness {
    pub fn update(&mut self, arrival_us: i64, rtp_ts: u32, rate: u32) -> u32 {
        let ext = match self.ext_ts {
            None => rtp_ts as i64,
            Some((last, ext)) => ext + rtp_ts.wrapping_sub(last) as i32 as i64,
        };
        self.ext_ts = Some((rtp_ts, ext));
        let media_us = ext * 1_000_000 / rate as i64;
        let transit = arrival_us - media_us;
        self.window.push_back((arrival_us, transit));
        while self.window.front().is_some_and(|&(t, _)| arrival_us - t > 3_000_000) {
            self.window.pop_front();
        }
        let base = self.window.iter().map(|&(_, x)| x).min().unwrap_or(transit);
        let worst = self.window.iter().map(|&(_, x)| x - base).max().unwrap_or(0);
        worst.clamp(0, u32::MAX as i64) as u32
    }
}

pub fn new_shared(buffer_ms: u32) -> Arc<Shared> {
    Arc::new(Shared {
        ring: Ring::new((buffer_ms as usize * 96).max(4096)), // up to 96 kHz
        src_rate: AtomicU32::new(0),
        generation: AtomicU32::new(0),
        active: AtomicBool::new(false),
        stop: AtomicBool::new(false),
        lost_packets: AtomicU64::new(0),
        underruns: AtomicU64::new(0),
        packets: AtomicU64::new(0),
        jitter_us: AtomicU32::new(0),
        buffered_us: AtomicU32::new(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goertzel_db(x: &[f32], rate: f64, freq: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq / rate;
        let (mut s1, mut s2) = (0f64, 0f64);
        for &v in x {
            let s = v as f64 + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        let p = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
        10.0 * (p / (x.len() as f64 / 2.0).powi(2)).max(1e-30).log10()
    }

    /// 1 kHz at 32 kHz in, 48 kHz out, with the sender's clock 0.05% fast:
    /// the buffer must stay near the target and the tone must stay clean.
    #[test]
    fn resamples_cleanly_and_tracks_drift() {
        let shared = new_shared(200);
        shared.src_rate.store(32000, Ordering::Release);
        let mut r = Reader::new(shared.clone(), 48000, 10);
        let mut phase = 0f64;
        let mut out = vec![0f32; 96 * 2]; // 2 ms blocks
        let mut left = Vec::new();
        let src_per_block = 64.0 * 1.0005; // sender slightly fast
        let mut owed = 0f64;
        for block in 0..15000 {
            // 30 s of audio
            owed += src_per_block;
            while owed >= 1.0 {
                let v = (phase * 2.0 * std::f64::consts::PI).sin() as f32 * 0.5;
                shared.ring.push([v, v]);
                phase += 1000.0 / 32000.0;
                owed -= 1.0;
            }
            r.read(&mut out);
            if block > 10000 {
                left.extend(out.iter().step_by(2));
            }
        }
        let fill = shared.ring.frames_available();
        assert!(fill < 32 * 10 * 3, "buffer grew to {fill} frames");
        assert_eq!(shared.underruns.load(Ordering::Relaxed), 0);
        // 0.2 s window: wide enough in frequency for the drift-shifted tone
        // (the sender's 0.05% fast clock makes it ~1000.5 Hz here).
        let left = &left[left.len() - 9600..];
        let tone = goertzel_db(left, 48000.0, 1000.0);
        let spur = [1500.0, 3000.0, 15000.0, 17000.0, 31000.0 - 16000.0]
            .iter()
            .map(|&f| goertzel_db(left, 48000.0, f))
            .fold(f64::MIN, f64::max);
        assert!(tone > -7.0, "tone level {tone:.1} dB");
        assert!(tone - spur > 60.0, "spurs only {:.1} dB below the tone", tone - spur);
    }

    #[test]
    fn primes_then_underruns_to_silence() {
        let shared = new_shared(200);
        shared.src_rate.store(48000, Ordering::Release);
        let mut r = Reader::new(shared.clone(), 48000, 10);
        let mut out = vec![1f32; 96 * 2];
        assert_eq!(r.read(&mut out), 0, "nothing buffered yet");
        assert!(out.iter().all(|&s| s == 0.0));
        for _ in 0..480 {
            shared.ring.push([0.25, 0.25]);
        }
        assert_eq!(r.read(&mut out), 96);
        // drain everything: next read underruns
        for _ in 0..10 {
            r.read(&mut out);
        }
        assert!(shared.underruns.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn lateness_tracks_the_worst_recent_delay() {
        let mut l = Lateness::default();
        // 2 ms packets at 48 kHz (96 samples), all on time
        for i in 0..100i64 {
            assert_eq!(l.update(i * 2000, (i * 96) as u32, 48000), 0);
        }
        // one packet 15 ms late
        let j = l.update(100 * 2000 + 15_000, (100 * 96) as u32, 48000);
        assert!((14_900..=15_100).contains(&j), "{j}");
        // 4 s later, back on time: the spike has aged out of the window
        let mut last = 0;
        for i in 101..2200i64 {
            last = l.update(i * 2000, (i * 96) as u32, 48000);
        }
        assert_eq!(last, 0);
    }

    #[test]
    fn ring_is_fifo_and_bounded() {
        let ring = Ring::new(4);
        for i in 0..4 {
            assert!(ring.push([i as f32, 0.0]));
        }
        assert!(!ring.push([9.0, 0.0]), "full");
        assert_eq!(ring.pop(), Some([0.0, 0.0]));
        ring.skip(2);
        assert_eq!(ring.pop(), Some([3.0, 0.0]));
        assert_eq!(ring.pop(), None);
    }
}
