//! RTP/JPEG packetizer (RFC 2435): turns a baseline JPEG file (for example a
//! UVC camera's MJPEG frame) into RTP packets without re-encoding it.
//!
//! RFC 2435 carries the quantization tables in-band (Q=255) but assumes the
//! standard Huffman tables. UVC cameras normally omit DHT (meaning "standard")
//! or send the standard ones; a frame with custom Huffman tables is rejected.

use anyhow::{Result, bail};

use crate::jpeg_tables as t;

/// What the packetizer needs from a JPEG file.
#[derive(Debug)]
pub struct JpegInfo<'a> {
    pub width: u16,
    pub height: u16,
    /// RFC 2435 type: 0 = 4:2:2, 1 = 4:2:0 (+64 when restart markers are used).
    pub kind: u8,
    pub dri: u16,
    /// Luma table then chroma table, zigzag order as in DQT.
    pub qtables: Vec<u8>,
    pub qprecision: u8,
    pub scan: &'a [u8],
}

pub fn parse(j: &[u8]) -> Result<JpegInfo<'_>> {
    if j.len() < 4 || j[0] != 0xFF || j[1] != 0xD8 {
        bail!("not a JPEG (no SOI)");
    }
    let mut q: [Option<(u8, Vec<u8>)>; 4] = Default::default();
    let mut sof: Option<(u16, u16, u8, u8, u8, u8)> = None; // w, h, y sampling, y/cb/cr tq
    let mut dri = 0u16;
    let mut i = 2;
    loop {
        // skip fill bytes
        while i < j.len() && j[i] == 0xFF && j.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if i + 4 > j.len() || j[i] != 0xFF {
            bail!("truncated JPEG header");
        }
        let marker = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        let body = j.get(i + 4..i + 2 + len).ok_or_else(|| anyhow::anyhow!("truncated segment"))?;
        match marker {
            0xDB => {
                let mut b = body;
                while !b.is_empty() {
                    let pq = b[0] >> 4;
                    let tq = (b[0] & 3) as usize;
                    let n = if pq == 1 { 128 } else { 64 };
                    let tab = b.get(1..1 + n).ok_or_else(|| anyhow::anyhow!("short DQT"))?;
                    q[tq] = Some((pq, tab.to_vec()));
                    b = &b[1 + n..];
                }
            }
            0xC0 | 0xC1 => {
                if body.len() < 15 || body[5] != 3 {
                    bail!("only 3-component (YCbCr) JPEG can be sent as RTP/JPEG");
                }
                let h = u16::from_be_bytes([body[1], body[2]]);
                let w = u16::from_be_bytes([body[3], body[4]]);
                let (ys, ytq) = (body[7], body[8]);
                let (cbs, cbtq, crs, crtq) = (body[10], body[11], body[13], body[14]);
                if cbs != 0x11 || crs != 0x11 {
                    bail!("unsupported chroma sampling for RTP/JPEG");
                }
                sof = Some((w, h, ys, ytq, cbtq, crtq));
            }
            0xC2..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                bail!("progressive/lossless JPEG (SOF{:X}) cannot be sent as RTP/JPEG", marker & 0xF)
            }
            0xC4 => check_standard_huffman(body)?,
            0xDD => {
                if body.len() >= 2 {
                    dri = u16::from_be_bytes([body[0], body[1]]);
                }
            }
            0xDA => {
                let start = i + 2 + len;
                let mut end = j.len();
                // Scan data ends at EOI; cameras sometimes pad after it.
                if let Some(p) = j[start..].windows(2).rposition(|w| w == [0xFF, 0xD9]) {
                    end = start + p;
                }
                let (w, h, ys, ytq, ctq, crtq) = sof.ok_or_else(|| anyhow::anyhow!("SOS before SOF"))?;
                // RFC 2435 has one chroma table. Cameras like the Logitech C920
                // give Cb and Cr separate (but identical) tables: that's fine.
                if ctq != crtq && q[ctq as usize & 3] != q[crtq as usize & 3] {
                    bail!("Cb and Cr use different quantization tables, which RTP/JPEG cannot carry");
                }
                let kind = match ys {
                    0x21 => 0,
                    0x22 => 1,
                    _ => bail!("luma sampling {ys:#x} is neither 4:2:2 nor 4:2:0"),
                };
                if w == 0 || h == 0 || w > 2040 || h > 2040 || w % 8 != 0 || h % 8 != 0 {
                    bail!("{w}x{h} cannot be described in RTP/JPEG (multiple of 8, max 2040)");
                }
                let mut qtables = Vec::with_capacity(128);
                let mut qprecision = 0;
                for (n, tq) in [ytq, ctq].into_iter().enumerate() {
                    let (pq, tab) = q[tq as usize & 3]
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("missing quantization table {tq}"))?;
                    if *pq == 1 {
                        qprecision |= 1 << n;
                    }
                    qtables.extend_from_slice(tab);
                }
                return Ok(JpegInfo {
                    width: w,
                    height: h,
                    kind: kind + if dri != 0 { 64 } else { 0 },
                    dri,
                    qtables,
                    qprecision,
                    scan: &j[start..end],
                });
            }
            _ => {}
        }
        i += 2 + len;
    }
}

fn check_standard_huffman(mut b: &[u8]) -> Result<()> {
    while b.len() >= 17 {
        let (class, id) = (b[0] >> 4, b[0] & 0xF);
        let bits = &b[1..17];
        let n: usize = bits.iter().map(|&x| x as usize).sum();
        let vals = b.get(17..17 + n).ok_or_else(|| anyhow::anyhow!("short DHT"))?;
        let (sb, sv): (&[u8], &[u8]) = match (class, id) {
            (0, 0) => (&t::DC_LUMA_BITS, &t::DC_LUMA_VALS),
            (1, 0) => (&t::AC_LUMA_BITS, &t::AC_LUMA_VALS),
            (0, 1) => (&t::DC_CHROMA_BITS, &t::DC_CHROMA_VALS),
            (1, 1) => (&t::AC_CHROMA_BITS, &t::AC_CHROMA_VALS),
            _ => bail!("unexpected Huffman table {class}/{id}"),
        };
        if bits != sb || vals != sv {
            bail!("JPEG uses custom Huffman tables, which RTP/JPEG cannot carry");
        }
        b = &b[17 + n..];
    }
    Ok(())
}

/// Builds RTP packets for successive frames.
pub struct Packetizer {
    pub ssrc: u32,
    seq: u16,
    mtu: usize,
}

impl Packetizer {
    pub fn new(ssrc: u32, mtu: usize) -> Self {
        Self { ssrc, seq: (ssrc >> 16) as u16, mtu: mtu.max(200) }
    }

    /// Call `emit` for each RTP packet of one frame.
    pub fn packetize(&mut self, info: &JpegInfo, timestamp: u32, mut emit: impl FnMut(&[u8])) {
        let mut pkt = Vec::with_capacity(self.mtu + 64);
        let mut offset = 0usize;
        let scan = info.scan;
        loop {
            pkt.clear();
            pkt.extend_from_slice(&[0x80, 26]);
            pkt.extend_from_slice(&self.seq.to_be_bytes());
            pkt.extend_from_slice(&timestamp.to_be_bytes());
            pkt.extend_from_slice(&self.ssrc.to_be_bytes());
            let o = (offset as u32).to_be_bytes();
            pkt.extend_from_slice(&[
                0, o[1], o[2], o[3], info.kind, 255,
                (info.width / 8) as u8, (info.height / 8) as u8,
            ]);
            if info.dri != 0 {
                pkt.extend_from_slice(&info.dri.to_be_bytes());
                pkt.extend_from_slice(&[0xFF, 0xFF]); // F=1 L=1 count=0x3FFF
            }
            if offset == 0 {
                pkt.extend_from_slice(&[0, info.qprecision]);
                pkt.extend_from_slice(&(info.qtables.len() as u16).to_be_bytes());
                pkt.extend_from_slice(&info.qtables);
            }
            let room = self.mtu.saturating_sub(pkt.len()).max(1);
            let n = room.min(scan.len() - offset);
            pkt.extend_from_slice(&scan[offset..offset + n]);
            offset += n;
            if offset >= scan.len() {
                pkt[1] |= 0x80; // marker: last packet of the frame
            }
            self.seq = self.seq.wrapping_add(1);
            emit(&pkt);
            if offset >= scan.len() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{rtp, rtpjpeg::Depacketizer};

    fn jpeg(w: u16, h: u16, sampling: jpeg_encoder::SamplingFactor) -> Vec<u8> {
        let mut rgb = vec![0u8; w as usize * h as usize * 3];
        for (i, p) in rgb.chunks_mut(3).enumerate() {
            p.copy_from_slice(&[(i % 251) as u8, (i / 7 % 256) as u8, 128]);
        }
        let mut out = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut out, 85);
        enc.set_sampling_factor(sampling);
        enc.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        out
    }

    fn decode(j: &[u8]) -> (usize, usize, Vec<u8>) {
        use zune_core::bytestream::ZCursor;
        let mut d = zune_jpeg::JpegDecoder::new(ZCursor::new(j));
        let px = d.decode().unwrap();
        let (w, h) = d.dimensions().unwrap();
        (w, h, px)
    }

    fn round_trip(sampling: jpeg_encoder::SamplingFactor, kind: u8) {
        let original = jpeg(320, 240, sampling);
        let info = parse(&original).unwrap();
        assert_eq!((info.width, info.height, info.kind), (320, 240, kind));
        let mut pay = Packetizer::new(0x1234_5678, 1400);
        let mut depay = Depacketizer::new();
        let mut rebuilt = None;
        let mut packets = 0;
        pay.packetize(&info, 9000, |p| {
            packets += 1;
            assert!(p.len() <= 1400);
            let (h, payload) = rtp::parse(p).unwrap();
            if let Some(j) = depay.push(&h, payload) {
                rebuilt = Some(j);
            }
        });
        assert!(packets > 1);
        let rebuilt = rebuilt.expect("frame reassembled");
        // Same pixels after the trip: the scan data was carried unchanged.
        assert_eq!(decode(&original), decode(&rebuilt));
    }

    #[test]
    fn round_trip_422() {
        round_trip(jpeg_encoder::SamplingFactor::F_2_1, 0);
    }

    #[test]
    fn round_trip_420() {
        round_trip(jpeg_encoder::SamplingFactor::F_2_2, 1);
    }

    /// Like a Logitech C920 frame: Cr gets its own table 2, identical to Cb's table 1.
    #[test]
    fn accepts_identical_separate_cb_cr_tables() {
        let mut j = jpeg(320, 240, jpeg_encoder::SamplingFactor::F_2_1);
        let sof = j.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        j[sof + 4 + 14] = 2; // Cr -> table 2
        let dqt = j.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
        let info = parse(&j);
        assert!(info.is_err(), "table 2 does not exist yet");
        // find table 1 and append a DQT segment with a copy of it as table 2
        let mut i = dqt;
        let mut t1 = None;
        while t1.is_none() {
            let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
            let mut b = i + 4;
            while b < i + 2 + len {
                if j[b] & 3 == 1 {
                    t1 = Some(j[b + 1..b + 65].to_vec());
                }
                b += 65;
            }
            i += 2 + len;
        }
        let mut seg = vec![0xFF, 0xDB, 0, 67, 0x02];
        seg.extend_from_slice(&t1.unwrap());
        j.splice(2..2, seg);
        let info = parse(&j).unwrap();
        assert_eq!(info.qtables.len(), 128);
        // a different table 2 must be refused
        j[5 + 10] ^= 1;
        assert!(parse(&j).is_err());
    }

    #[test]
    fn rejects_non_jpeg_and_odd_layouts() {
        assert!(parse(b"hello").is_err());
        let j = jpeg(64, 64, jpeg_encoder::SamplingFactor::F_1_1); // 4:4:4
        assert!(parse(&j).is_err());
    }
}
