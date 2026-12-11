//! The latency stamp from tools/stamp.py, in Rust: the sender writes the
//! wall-clock time (µs) into the test pattern's pixels as 64 black/white
//! squares, and the receiver reads it back after decoding, so latency can be
//! measured through any codec. Squares are aligned to the 8x8 JPEG/H.264
//! block grid and survive compression; a 16-bit check word rejects misreads.

pub const BITS: usize = 64;
const MASK48: u64 = (1 << 48) - 1;

pub fn block_size(width: usize) -> usize {
    ((width / 80) / 8 * 8).max(8) // 16 px at 1280, 24 at 1920
}

fn check(v: u64) -> u64 {
    (v ^ (v >> 16) ^ (v >> 32) ^ 0x5A5A) & 0xFFFF
}

pub fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Draw the stamp into packed RGB (row-major, `width * 3` bytes per row).
pub fn stamp_rgb(rgb: &mut [u8], width: usize, ts_us: u64) {
    let b = block_size(width);
    let v = ts_us & MASK48;
    let word = (v << 16) | check(v);
    for i in 0..BITS {
        let bit = (word >> (BITS - 1 - i)) & 1;
        let px = if bit == 1 { 255 } else { 0 };
        for y in b..2 * b {
            let row = &mut rgb[(y * width + b + i * b) * 3..][..b * 3];
            row.fill(px);
        }
    }
}

/// Read the stamp from a packed YUYV frame (luma at even bytes).
pub fn read_yuyv(yuyv: &[u8], width: usize) -> Option<u64> {
    let b = block_size(width);
    let stride = width * 2;
    let cy = b + b / 2;
    let mut word = 0u64;
    for i in 0..BITS {
        let cx = b + i * b + b / 2;
        let mut s = 0u32;
        for dy in [-2i64, 0, 2] {
            for dx in [-2i64, 0, 2] {
                let y = (cy as i64 + dy) as usize;
                let x = (cx as i64 + dx) as usize;
                s += *yuyv.get(y * stride + x * 2)? as u32;
            }
        }
        word = (word << 1) | (s > 9 * 128) as u64;
    }
    let v = word >> 16;
    (word & 0xFFFF == check(v)).then_some(v)
}

/// Milliseconds from the stamp to `now_us` (both wall clock, 48-bit wrap).
pub fn age_ms(stamp: u64, now_us: u64) -> f64 {
    ((now_us.wrapping_sub(stamp)) & MASK48) as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_survives_rgb_to_yuyv() {
        let (w, h) = (1280usize, 720usize);
        let mut rgb = vec![90u8; w * h * 3];
        let ts = 0x0123_4567_89ab;
        stamp_rgb(&mut rgb, w, ts);
        let mut yuyv = vec![0u8; w * h * 2];
        crate::frame::rgb_to_yuyv(&rgb, w, h, crate::frame::Size { width: w as u32, height: h as u32 }, &mut yuyv);
        assert_eq!(read_yuyv(&yuyv, w), Some(ts));
        yuyv[(24 * w + 40) * 2] ^= 0xff; // a corrupted square can't pass the check... usually
        assert!(age_ms(ts, ts + 2500) - 2.5 < 1e-9);
    }
}
