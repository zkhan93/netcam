//! RTP/JPEG depacketizer (RFC 2435): reassembles fragments into a complete
//! baseline JPEG file, rebuilding the headers the payload format leaves out.
//!
//! Tolerant of what real senders do:
//! - GStreamer `rtpjpegpay` sends Q=255 with two in-band quantization tables.
//! - ffmpeg sends Q=255 with a single 64-byte table shared by luma and chroma
//!   (GStreamer's own depayloader mis-decodes that; we reuse the one table).
//! - Q < 128 means "derive the tables from Q" (RFC 2435 appendix A).

use crate::jpeg_tables as t;
use crate::rtp::RtpHeader;

pub const PAYLOAD_TYPE: u8 = 26;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub frames: u64,
    /// Frames dropped because a fragment was missing or malformed.
    pub dropped: u64,
}

pub struct Depacketizer {
    timestamp: Option<u32>,
    expected_offset: u32,
    next_seq: Option<u16>,
    broken: bool,
    scan: Vec<u8>,
    // header fields from the first fragment (offset 0)
    kind: u8,
    width: u16,
    height: u16,
    dri: u16,
    qtables: Vec<u8>,
    qprecision: u8,
    /// Last in-band tables per Q value >= 128 (RFC: may be sent once, then reused).
    cached_tables: Vec<(u8, Vec<u8>, u8)>,
    pub stats: Stats,
}

impl Default for Depacketizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Depacketizer {
    pub fn new() -> Self {
        Self {
            timestamp: None,
            expected_offset: 0,
            next_seq: None,
            broken: false,
            scan: Vec::with_capacity(512 * 1024),
            kind: 0,
            width: 0,
            height: 0,
            dri: 0,
            qtables: Vec::new(),
            qprecision: 0,
            cached_tables: Vec::new(),
            stats: Stats::default(),
        }
    }

    /// Feed one RTP packet. Returns a complete JPEG file when a frame finishes.
    pub fn push(&mut self, hdr: &RtpHeader, payload: &[u8]) -> Option<Vec<u8>> {
        if hdr.payload_type != PAYLOAD_TYPE {
            return None;
        }
        let seq_ok = self.next_seq.is_none_or(|s| s == hdr.sequence);
        self.next_seq = Some(hdr.sequence.wrapping_add(1));

        if self.timestamp != Some(hdr.timestamp) {
            // A new frame started; anything unfinished from the old one is lost.
            if self.timestamp.is_some() && !self.scan.is_empty() {
                self.stats.dropped += 1;
            }
            self.timestamp = Some(hdr.timestamp);
            self.expected_offset = 0;
            self.broken = false;
            self.scan.clear();
        } else if !seq_ok {
            self.broken = true;
        }

        if self.broken || self.parse_fragment(payload).is_none() {
            self.broken = true;
        }

        if !hdr.marker {
            return None;
        }
        // Marker: last packet of this frame.
        let done = !self.broken && !self.scan.is_empty();
        let out = if done { Some(self.build_jpeg()) } else { None };
        if done {
            self.stats.frames += 1;
        } else {
            self.stats.dropped += 1;
        }
        self.timestamp = None;
        self.scan.clear();
        out
    }

    fn parse_fragment(&mut self, p: &[u8]) -> Option<()> {
        if p.len() < 8 {
            return None;
        }
        let offset = u32::from_be_bytes([0, p[1], p[2], p[3]]);
        let kind = p[4];
        let q = p[5];
        let width = p[6] as u16 * 8;
        let height = p[7] as u16 * 8;
        let mut i = 8;
        if offset != self.expected_offset {
            return None; // gap or reordering: drop the frame
        }
        let mut dri = 0;
        if (64..128).contains(&kind) {
            let r = p.get(i..i + 4)?;
            dri = u16::from_be_bytes([r[0], r[1]]);
            i += 4;
        }
        if offset == 0 {
            if kind & 0x3f > 1 || width == 0 || height == 0 {
                return None; // only types 0 (4:2:2) and 1 (4:2:0) are defined
            }
            self.kind = kind & 0x3f;
            self.width = width;
            self.height = height;
            self.dri = dri;
            if q >= 128 {
                let h = p.get(i..i + 4)?;
                let precision = h[1];
                let len = u16::from_be_bytes([h[2], h[3]]) as usize;
                i += 4;
                if len > 0 {
                    let tables = p.get(i..i + len)?.to_vec();
                    i += len;
                    self.cached_tables.retain(|(cq, _, _)| *cq != q);
                    self.cached_tables.push((q, tables, precision));
                }
                let (_, tables, precision) = self.cached_tables.iter().find(|(cq, _, _)| *cq == q)?;
                self.qtables = tables.clone();
                self.qprecision = *precision;
            } else {
                self.qtables = t::tables_for_q(q).to_vec();
                self.qprecision = 0;
            }
        }
        let data = p.get(i..)?;
        self.scan.extend_from_slice(data);
        self.expected_offset = offset + data.len() as u32;
        Some(())
    }

    /// Build SOI, DQT, DRI, SOF0, DHT and SOS, then the scan data and EOI.
    fn build_jpeg(&self) -> Vec<u8> {
        let mut j = Vec::with_capacity(self.scan.len() + 700);
        j.extend_from_slice(&[0xFF, 0xD8]);

        // Split the in-band tables into luma and chroma (8- or 16-bit entries).
        let mut tables: Vec<(u8, &[u8])> = Vec::new();
        let mut rest = &self.qtables[..];
        for n in 0..2u8 {
            let size = if self.qprecision & (1 << n) != 0 { 128 } else { 64 };
            if rest.len() >= size {
                let (a, b) = rest.split_at(size);
                tables.push((n, a));
                rest = b;
            }
        }
        if tables.len() == 1 {
            // One table for everything (ffmpeg): use it for chroma too.
            tables.push((1, tables[0].1));
        }
        for (id, tab) in &tables {
            let pq = if tab.len() == 128 { 1 } else { 0 };
            seg(&mut j, 0xDB, &[&[(pq << 4) | id], tab]);
        }
        if self.dri != 0 {
            seg(&mut j, 0xDD, &[&self.dri.to_be_bytes()]);
        }
        let y_sampling = if self.kind == 0 { 0x21 } else { 0x22 };
        let (w, h) = (self.width.to_be_bytes(), self.height.to_be_bytes());
        seg(
            &mut j,
            0xC0,
            &[&[8, h[0], h[1], w[0], w[1], 3, 0, y_sampling, 0, 1, 0x11, 1, 2, 0x11, 1]],
        );
        seg(&mut j, 0xC4, &[&[0x00], &t::DC_LUMA_BITS, &t::DC_LUMA_VALS]);
        seg(&mut j, 0xC4, &[&[0x10], &t::AC_LUMA_BITS, &t::AC_LUMA_VALS]);
        seg(&mut j, 0xC4, &[&[0x01], &t::DC_CHROMA_BITS, &t::DC_CHROMA_VALS]);
        seg(&mut j, 0xC4, &[&[0x11], &t::AC_CHROMA_BITS, &t::AC_CHROMA_VALS]);
        seg(&mut j, 0xDA, &[&[3, 0, 0x00, 1, 0x11, 2, 0x11, 0, 63, 0]]);
        j.extend_from_slice(&self.scan);
        if !self.scan.ends_with(&[0xFF, 0xD9]) {
            j.extend_from_slice(&[0xFF, 0xD9]);
        }
        j
    }

    /// Size of the frame currently being received (from the last offset-0 fragment).
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }
}

fn seg(j: &mut Vec<u8>, marker: u8, parts: &[&[u8]]) {
    let len: usize = parts.iter().map(|p| p.len()).sum::<usize>() + 2;
    j.extend_from_slice(&[0xFF, marker]);
    j.extend_from_slice(&(len as u16).to_be_bytes());
    for p in parts {
        j.extend_from_slice(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdr(seq: u16, ts: u32, marker: bool) -> RtpHeader {
        RtpHeader { marker, payload_type: 26, sequence: seq, timestamp: ts, ssrc: 1 }
    }

    fn frag(offset: u32, q: u8, tables: Option<&[u8]>, data: &[u8]) -> Vec<u8> {
        let o = offset.to_be_bytes();
        let mut p = vec![0, o[1], o[2], o[3], 1, q, 40, 30];
        if let Some(t) = tables {
            p.extend_from_slice(&[0, 0]);
            p.extend_from_slice(&(t.len() as u16).to_be_bytes());
            p.extend_from_slice(t);
        }
        p.extend_from_slice(data);
        p
    }

    #[test]
    fn reassembles_two_fragments() {
        let mut d = Depacketizer::new();
        let tabs = [7u8; 128];
        assert!(d.push(&hdr(1, 90, false), &frag(0, 255, Some(&tabs), b"abc")).is_none());
        let jpeg = d.push(&hdr(2, 90, true), &frag(3, 255, None, b"def")).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(jpeg.windows(6).any(|w| w == b"abcdef"));
        assert!(jpeg.ends_with(&[0xFF, 0xD9]));
        assert_eq!(d.stats, Stats { frames: 1, dropped: 0 });
        assert_eq!(d.size(), (320, 240));
    }

    #[test]
    fn drops_frame_with_missing_packet() {
        let mut d = Depacketizer::new();
        let tabs = [7u8; 128];
        d.push(&hdr(1, 90, false), &frag(0, 255, Some(&tabs), b"abc"));
        // sequence 2 lost
        assert!(d.push(&hdr(3, 90, true), &frag(6, 255, None, b"ghi")).is_none());
        assert_eq!(d.stats.dropped, 1);
        // next frame is fine again
        d.push(&hdr(4, 180, false), &frag(0, 255, Some(&tabs), b"abc"));
        assert!(d.push(&hdr(5, 180, true), &frag(3, 255, None, b"def")).is_some());
    }

    #[test]
    fn single_table_is_used_for_chroma_too() {
        let mut d = Depacketizer::new();
        let tabs = [9u8; 64];
        let jpeg = d.push(&hdr(1, 1, true), &frag(0, 255, Some(&tabs), b"x")).unwrap();
        let dqt = jpeg.windows(2).filter(|w| w == &[0xFF, 0xDB]).count();
        assert_eq!(dqt, 2);
    }

    #[test]
    fn q_below_128_uses_rfc_tables() {
        let mut d = Depacketizer::new();
        let jpeg = d.push(&hdr(1, 1, true), &frag(0, 50, None, b"x")).unwrap();
        let pos = jpeg.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
        assert_eq!(&jpeg[pos + 5..pos + 8], &[16, 11, 12]);
    }
}
