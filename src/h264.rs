//! RTP payload format for H.264 (RFC 6184), the parts netcam needs.
//!
//! - Packetizer: one access unit (Annex-B, start codes) -> RTP packets:
//!   small NAL units go as single-NAL packets, large ones as FU-A fragments.
//!   The marker bit ends the access unit.
//! - Depacketizer: RTP -> access units in Annex-B form, ready for a decoder.
//!   On a lost packet it drops frames until the next keyframe (IDR) and says
//!   so, so the receiver can ask the sender for one right away.

use crate::rtp::RtpHeader;

/// RTP payload type netcam uses for H.264 (dynamic range; JPEG is 26).
pub const PAYLOAD_TYPE: u8 = 97;

const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const STAP_A: u8 = 24;
const FU_A: u8 = 28;

/// NAL units of an Annex-B byte stream, without their start codes.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        // a 4-byte start code leaves one zero before the next 00 00 01
        while e > s && data[e - 1] == 0 && k + 1 < starts.len() {
            e -= 1;
        }
        if e > s {
            nals.push(&data[s..e]);
        }
    }
    nals
}

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

/// Whether an Annex-B access unit contains a keyframe (IDR slice or SPS).
pub fn is_keyframe(au: &[u8]) -> bool {
    split_annexb(au).iter().any(|n| matches!(nal_type(n), NAL_IDR | NAL_SPS))
}

pub struct Packetizer {
    pub ssrc: u32,
    seq: u16,
    mtu: usize,
}

impl Packetizer {
    pub fn new(ssrc: u32, mtu: usize) -> Self {
        Self { ssrc, seq: (ssrc >> 8) as u16, mtu: mtu.max(200) }
    }

    fn header(&mut self, pkt: &mut Vec<u8>, ts: u32, marker: bool) {
        pkt.clear();
        pkt.extend_from_slice(&[0x80, PAYLOAD_TYPE | if marker { 0x80 } else { 0 }]);
        pkt.extend_from_slice(&self.seq.to_be_bytes());
        pkt.extend_from_slice(&ts.to_be_bytes());
        pkt.extend_from_slice(&self.ssrc.to_be_bytes());
        self.seq = self.seq.wrapping_add(1);
    }

    /// Call `emit` for each RTP packet of one access unit.
    pub fn packetize(&mut self, au: &[u8], ts: u32, mut emit: impl FnMut(&[u8])) {
        let nals = split_annexb(au);
        let room = self.mtu - 12;
        let mut pkt = Vec::with_capacity(self.mtu);
        for (k, nal) in nals.iter().enumerate() {
            let last_nal = k + 1 == nals.len();
            if nal.len() <= room {
                self.header(&mut pkt, ts, last_nal);
                pkt.extend_from_slice(nal);
                emit(&pkt);
                continue;
            }
            // FU-A: indicator keeps NRI, type 28; header has S/E + NAL type.
            let indicator = (nal[0] & 0xe0) | FU_A;
            let body = &nal[1..];
            let chunk = room - 2;
            let n = body.len().div_ceil(chunk);
            for (j, part) in body.chunks(chunk).enumerate() {
                let (start, end) = (j == 0, j + 1 == n);
                self.header(&mut pkt, ts, last_nal && end);
                let fu = (nal[0] & 0x1f) | if start { 0x80 } else { 0 } | if end { 0x40 } else { 0 };
                pkt.extend_from_slice(&[indicator, fu]);
                pkt.extend_from_slice(part);
                emit(&pkt);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Depacketized {
    /// A complete access unit in Annex-B form.
    Frame { au: Vec<u8>, keyframe: bool },
    /// Packets were lost: frames are dropped until the next keyframe.
    /// The receiver should request one.
    Lost,
}

#[derive(Default)]
pub struct Depacketizer {
    au: Vec<u8>,
    timestamp: Option<u32>,
    next_seq: Option<u16>,
    fu_open: bool,
    broken: bool,
    waiting_for_key: bool,
    pub frames: u64,
    pub dropped: u64,
}

impl Depacketizer {
    pub fn new() -> Self {
        Self { waiting_for_key: true, ..Default::default() }
    }

    fn push_nal(&mut self, nal: &[u8]) {
        self.au.extend_from_slice(&[0, 0, 0, 1]);
        self.au.extend_from_slice(nal);
    }

    pub fn push(&mut self, hdr: &RtpHeader, payload: &[u8]) -> Option<Depacketized> {
        if hdr.payload_type != PAYLOAD_TYPE || payload.is_empty() {
            return None;
        }
        let mut event = None;
        if let Some(want) = self.next_seq
            && want != hdr.sequence
        {
            self.broken = true;
            if !self.waiting_for_key {
                self.waiting_for_key = true;
                event = Some(Depacketized::Lost);
            }
        }
        self.next_seq = Some(hdr.sequence.wrapping_add(1));
        if self.timestamp != Some(hdr.timestamp) {
            if !self.au.is_empty() {
                self.dropped += 1; // previous unit never saw its marker
            }
            self.au.clear();
            self.fu_open = false;
            self.broken = false;
            self.timestamp = Some(hdr.timestamp);
        }

        match payload[0] & 0x1f {
            1..=23 => self.push_nal(payload),
            STAP_A => {
                let mut p = &payload[1..];
                while p.len() >= 2 {
                    let n = u16::from_be_bytes([p[0], p[1]]) as usize;
                    if p.len() < 2 + n {
                        self.broken = true;
                        break;
                    }
                    self.push_nal(&p[2..2 + n]);
                    p = &p[2 + n..];
                }
            }
            FU_A if payload.len() >= 2 => {
                let (start, end) = (payload[1] & 0x80 != 0, payload[1] & 0x40 != 0);
                if start {
                    self.au.extend_from_slice(&[0, 0, 0, 1, (payload[0] & 0xe0) | (payload[1] & 0x1f)]);
                    self.fu_open = true;
                } else if !self.fu_open {
                    self.broken = true;
                }
                if self.fu_open {
                    self.au.extend_from_slice(&payload[2..]);
                }
                if end {
                    self.fu_open = false;
                }
            }
            _ => {}
        }

        if !hdr.marker {
            return event;
        }
        let au = std::mem::take(&mut self.au);
        self.timestamp = None;
        if self.broken || self.fu_open {
            self.dropped += 1;
            self.broken = false;
            self.fu_open = false;
            if !self.waiting_for_key {
                self.waiting_for_key = true;
                return Some(Depacketized::Lost);
            }
            return event;
        }
        let keyframe = is_keyframe(&au);
        if self.waiting_for_key && !keyframe {
            self.dropped += 1;
            return event.or(Some(Depacketized::Lost));
        }
        self.waiting_for_key = false;
        self.frames += 1;
        Some(Depacketized::Frame { au, keyframe })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtp;

    fn au(nals: &[&[u8]]) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(&[0, 0, 0, 1]);
            v.extend_from_slice(n);
        }
        v
    }

    fn big_nal(kind: u8, len: usize) -> Vec<u8> {
        let mut n = vec![0x60 | kind];
        n.extend((0..len).map(|i| (i % 251) as u8 + 1));
        n
    }

    fn round_trip(frames: &[Vec<u8>], drop_seq: Option<usize>) -> (Vec<Depacketized>, usize) {
        let mut pay = Packetizer::new(0x1234, 1400);
        let mut depay = Depacketizer::new();
        let mut out = Vec::new();
        let mut n = 0usize;
        for (i, f) in frames.iter().enumerate() {
            let mut pkts = Vec::new();
            pay.packetize(f, i as u32 * 3000, |p| pkts.push(p.to_vec()));
            for p in pkts {
                n += 1;
                if Some(n) == drop_seq {
                    continue;
                }
                let (h, payload) = rtp::parse(&p).unwrap();
                if let Some(e) = depay.push(&h, payload) {
                    out.push(e);
                }
            }
        }
        (out, n)
    }

    #[test]
    fn splits_annexb_with_3_and_4_byte_start_codes() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9];
        let nals = split_annexb(&data);
        assert_eq!(nals, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9][..]]);
    }

    #[test]
    fn keyframe_then_p_frames_survive_the_trip() {
        let key = au(&[&[0x67, 1, 2, 3], &[0x68, 4], &big_nal(NAL_IDR, 5000)]);
        let p = au(&[&big_nal(1, 3000)]);
        let (out, _) = round_trip(&[key.clone(), p.clone(), p.clone()], None);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], Depacketized::Frame { au: key, keyframe: true });
        assert_eq!(out[1], Depacketized::Frame { au: p, keyframe: false });
    }

    #[test]
    fn loss_drops_until_next_keyframe_and_asks_for_one() {
        let key = au(&[&[0x67, 1], &[0x68, 2], &big_nal(NAL_IDR, 5000)]);
        let p = au(&[&big_nal(1, 3000)]);
        // packets: key = 3 small + ... ; drop a packet inside the second frame
        let frames = vec![key.clone(), p.clone(), p.clone(), key.clone(), p.clone()];
        let (_, total) = round_trip(&frames, None);
        let (out, _) = round_trip(&frames, Some(8));
        assert!(total > 8);
        assert!(out.contains(&Depacketized::Lost), "{out:?}");
        let frames_out: Vec<bool> = out
            .iter()
            .filter_map(|e| match e {
                Depacketized::Frame { keyframe, .. } => Some(*keyframe),
                _ => None,
            })
            .collect();
        // first keyframe, then nothing until the second keyframe, then its P frame
        assert_eq!(frames_out, vec![true, true, false]);
    }

    #[test]
    fn packets_fit_the_mtu() {
        let mut pay = Packetizer::new(1, 1400);
        let mut max = 0;
        pay.packetize(&au(&[&big_nal(NAL_IDR, 100_000)]), 0, |p| max = max.max(p.len()));
        assert!(max <= 1400);
    }

    #[test]
    fn waits_for_a_keyframe_at_start() {
        let p = au(&[&big_nal(1, 100)]);
        let key = au(&[&[0x67, 1], &big_nal(NAL_IDR, 100)]);
        let (out, _) = round_trip(&[p.clone(), key.clone()], None);
        assert!(matches!(out[0], Depacketized::Lost));
        assert_eq!(out[1], Depacketized::Frame { au: key, keyframe: true });
    }
}
