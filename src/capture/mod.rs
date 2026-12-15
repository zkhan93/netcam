//! Where `netcam send` gets JPEG frames: a USB camera's native MJPEG
//! (Linux, `linux.rs`) or a generated test pattern (any OS).

use std::time::{Duration, Instant};

use anyhow::Result;

use crate::frame::Size;

#[cfg(target_os = "linux")]
pub mod linux;

pub struct Captured {
    /// When the frame became available here (used for the RTP timestamp).
    pub at: Instant,
    /// Older frames skipped to deliver this one (the sender was behind).
    pub stale_dropped: u32,
    /// Frames the driver flagged as damaged, skipped before this one.
    pub damaged_dropped: u32,
    /// How long the frame waited in the driver after capture (0 if unknown).
    pub queued: std::time::Duration,
}

pub trait FrameSource: Send {
    /// Block until the next complete JPEG frame and copy it into `out`.
    fn next_frame(&mut self, out: &mut Vec<u8>) -> Result<Captured>;
}

/// SMPTE-like colour bars with a moving bar, JPEG-encoded at a steady rate.
pub struct TestPattern {
    size: Size,
    period: Duration,
    next: Instant,
    n: u64,
    base: Vec<u8>,
    rgb: Vec<u8>,
}

impl TestPattern {
    pub fn new(size: Size, fps: u32) -> Self {
        const BARS: [[u8; 3]; 7] = [
            [192, 192, 192], [192, 192, 0], [0, 192, 192], [0, 192, 0],
            [192, 0, 192], [192, 0, 0], [0, 0, 192],
        ];
        let (w, h) = (size.width as usize, size.height as usize);
        let mut base = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let c = BARS[x * 7 / w];
                base[(y * w + x) * 3..][..3].copy_from_slice(&c);
            }
        }
        Self {
            size,
            period: Duration::from_secs_f64(1.0 / fps as f64),
            next: Instant::now(),
            n: 0,
            rgb: base.clone(),
            base,
        }
    }
}

impl FrameSource for TestPattern {
    fn next_frame(&mut self, out: &mut Vec<u8>) -> Result<Captured> {
        let now = Instant::now();
        if self.next > now {
            std::thread::sleep(self.next - now);
        }
        self.next = self.next.max(now) + self.period;
        let at = Instant::now();
        let (w, h) = (self.size.width as usize, self.size.height as usize);
        self.rgb.copy_from_slice(&self.base);
        let bar = (w / 32).max(2);
        let x0 = (self.n as usize * bar / 3) % (w - bar);
        for y in h * 2 / 3..h {
            for x in x0..x0 + bar {
                self.rgb[(y * w + x) * 3..][..3].copy_from_slice(&[255, 255, 255]);
            }
        }
        self.n += 1;
        // Wall-clock stamp in the pixels, for end-to-end latency measurement
        // (`netcam recv --measure`, tools/latency_probe.py).
        crate::stamp::stamp_rgb(&mut self.rgb, w, crate::stamp::now_us());
        out.clear();
        let mut enc = jpeg_encoder::Encoder::new(&mut *out, 80);
        enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_1); // 4:2:2 like UVC cameras
        enc.encode(&self.rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)?;
        Ok(Captured { at, stale_dropped: 0, damaged_dropped: 0, queued: Duration::ZERO })
    }
}
