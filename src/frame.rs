//! Frames in the camera's output format: packed YUYV 4:2:2, BT.601 limited range,
//! which every V4L2 consumer (browsers, Zoom, Cheese, OBS) accepts.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub fn yuyv_len(self) -> usize {
        self.width as usize * self.height as usize * 2
    }
}

impl std::str::FromStr for Size {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (w, h) = s.split_once('x').ok_or("size must look like 1280x720")?;
        let width: u32 = w.parse().map_err(|_| "bad width")?;
        let height: u32 = h.parse().map_err(|_| "bad height")?;
        if width == 0 || height == 0 || !width.is_multiple_of(2) {
            return Err("width must be even and both sides non-zero".into());
        }
        Ok(Size { width, height })
    }
}

/// Convert packed RGB (src_w x src_h) into YUYV at `out` size, scaling with
/// nearest-neighbour when the sizes differ.
pub fn rgb_to_yuyv(rgb: &[u8], src_w: usize, src_h: usize, out_size: Size, out: &mut [u8]) {
    let (ow, oh) = (out_size.width as usize, out_size.height as usize);
    assert_eq!(out.len(), ow * oh * 2);
    assert!(rgb.len() >= src_w * src_h * 3);
    let xmap: Vec<usize> = (0..ow).map(|x| (x * src_w / ow) * 3).collect();
    // Split rows across cores: a 720p frame is ~4 ms on one core.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let rows_per = oh.div_ceil(threads);
    std::thread::scope(|s| {
        for (band, chunk) in out.chunks_mut(rows_per * ow * 2).enumerate() {
            let xmap = &xmap;
            s.spawn(move || {
                convert_rows(rgb, src_w, src_h, ow, oh, band * rows_per, xmap, chunk)
            });
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn convert_rows(
    rgb: &[u8],
    src_w: usize,
    src_h: usize,
    ow: usize,
    oh: usize,
    y0: usize,
    xmap: &[usize],
    out: &mut [u8],
) {
    for (i, dst) in out.chunks_exact_mut(ow * 2).enumerate() {
        let y = y0 + i;
        let row = &rgb[(y * src_h / oh) * src_w * 3..];
        for (x, px) in dst.chunks_exact_mut(4).enumerate() {
            let a = &row[xmap[2 * x]..xmap[2 * x] + 3];
            let b = &row[xmap[2 * x + 1]..xmap[2 * x + 1] + 3];
            let (r0, g0, b0) = (a[0] as i32, a[1] as i32, a[2] as i32);
            let (r1, g1, b1) = (b[0] as i32, b[1] as i32, b[2] as i32);
            let (r, g, bl) = ((r0 + r1) / 2, (g0 + g1) / 2, (b0 + b1) / 2);
            px[0] = luma(r0, g0, b0);
            px[1] = (((-38 * r - 74 * g + 112 * bl + 128) >> 8) + 128) as u8;
            px[2] = luma(r1, g1, b1);
            px[3] = (((112 * r - 94 * g - 18 * bl + 128) >> 8) + 128) as u8;
        }
    }
}

/// Convert planar YUV 4:2:0 (decoded H.264, already limited-range BT.601)
/// into YUYV at `out` size, nearest-neighbour scaling, split across cores.
#[allow(clippy::too_many_arguments)]
pub fn yuv420_to_yuyv(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    strides: (usize, usize, usize),
    src_w: usize,
    src_h: usize,
    out_size: Size,
    out: &mut [u8],
) {
    let (ow, oh) = (out_size.width as usize, out_size.height as usize);
    assert_eq!(out.len(), ow * oh * 2);
    let xmap: Vec<usize> = (0..ow).map(|x| x * src_w / ow).collect();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let rows_per = oh.div_ceil(threads);
    std::thread::scope(|s| {
        for (band, chunk) in out.chunks_mut(rows_per * ow * 2).enumerate() {
            let xmap = &xmap;
            s.spawn(move || {
                for (i, dst) in chunk.chunks_exact_mut(ow * 2).enumerate() {
                    let sy = ((band * rows_per + i) * src_h / oh).min(src_h - 1);
                    let yr = &y[sy * strides.0..];
                    let ur = &u[(sy / 2) * strides.1..];
                    let vr = &v[(sy / 2) * strides.2..];
                    for (x, px) in dst.chunks_exact_mut(4).enumerate() {
                        let (x0, x1) = (xmap[2 * x], xmap[2 * x + 1]);
                        px[0] = yr[x0];
                        px[1] = ur[x0 / 2];
                        px[2] = yr[x1];
                        px[3] = vr[x0 / 2];
                    }
                }
            });
        }
    });
}

#[inline]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// A dark "NETCAM / NO SIGNAL" card with a moving marker, so apps keep getting
/// frames (and users see why) while the sender is away.
pub fn no_signal(size: Size, tick: u64, out: &mut [u8]) {
    let (w, h) = (size.width as usize, size.height as usize);
    for px in out.chunks_exact_mut(4) {
        px.copy_from_slice(&[40, 128, 40, 128]);
    }
    let scale = (w / 160).max(1);
    let line1 = "NETCAM";
    let line2 = "NO SIGNAL";
    let text_w = |s: &str| s.len() * 6 * scale;
    draw_text(out, w, (w - text_w(line1)) / 2, h / 2 - 10 * scale, scale, line1, 120);
    draw_text(out, w, (w - text_w(line2)) / 2, h / 2 + 2 * scale, scale, line2, 220);
    // marker sweeping along the bottom: shows the camera is alive
    let bar = (w / 20).max(2) & !1;
    let x0 = ((tick as usize * bar / 4) % (w - bar)) & !1;
    for y in h - h / 20..h - h / 40 {
        for x in x0..x0 + bar {
            out[(y * w + x) * 2] = 180;
        }
    }
}

fn draw_text(out: &mut [u8], w: usize, x0: usize, y0: usize, s: usize, text: &str, luma: u8) {
    for (i, ch) in text.chars().enumerate() {
        let g = glyph(ch);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) == 0 {
                    continue;
                }
                for dy in 0..s {
                    for dx in 0..s {
                        let x = x0 + (i * 6 + col) * s + dx;
                        let y = y0 + row * s + dy;
                        if let Some(p) = out.get_mut((y * w + x) * 2) {
                            *p = luma;
                        }
                    }
                }
            }
        }
    }
}

fn glyph(c: char) -> [u8; 7] {
    match c {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_and_black_map_to_limited_range() {
        let rgb = [255, 255, 255, 0, 0, 0];
        let mut out = [0u8; 4];
        rgb_to_yuyv(&rgb, 2, 1, Size { width: 2, height: 1 }, &mut out);
        assert_eq!(out[0], 235);
        assert_eq!(out[2], 16);
        assert!((out[1] as i32 - 128).abs() <= 1 && (out[3] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn scales_down() {
        let rgb = vec![255u8; 4 * 4 * 3];
        let mut out = vec![0u8; 2 * 2 * 2];
        rgb_to_yuyv(&rgb, 4, 4, Size { width: 2, height: 2 }, &mut out);
        assert!(out.chunks(2).all(|p| p[0] == 235));
    }

    #[test]
    fn no_signal_fills_frame() {
        let size = Size { width: 1280, height: 720 };
        let mut out = vec![0u8; size.yuyv_len()];
        no_signal(size, 3, &mut out);
        assert!(out.iter().any(|&b| b == 220)); // text drawn
    }

    #[test]
    fn parses_size() {
        assert_eq!("1280x720".parse::<Size>().unwrap(), Size { width: 1280, height: 720 });
        assert!("1281x720".parse::<Size>().is_err());
    }
}
