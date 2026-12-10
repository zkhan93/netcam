//! Minimal RTP (RFC 3550) header parsing.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}

/// Parse an RTP packet. Returns the header and the payload (padding and
/// header extension removed), or `None` if the packet is malformed.
pub fn parse(pkt: &[u8]) -> Option<(RtpHeader, &[u8])> {
    if pkt.len() < 12 || pkt[0] >> 6 != 2 {
        return None;
    }
    let padding = pkt[0] & 0x20 != 0;
    let extension = pkt[0] & 0x10 != 0;
    let csrc_count = (pkt[0] & 0x0f) as usize;
    let hdr = RtpHeader {
        marker: pkt[1] & 0x80 != 0,
        payload_type: pkt[1] & 0x7f,
        sequence: u16::from_be_bytes([pkt[2], pkt[3]]),
        timestamp: u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]),
        ssrc: u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]),
    };
    let mut start = 12 + 4 * csrc_count;
    if extension {
        let ext = pkt.get(start..start + 4)?;
        start += 4 + 4 * u16::from_be_bytes([ext[2], ext[3]]) as usize;
    }
    let mut end = pkt.len();
    if padding {
        end = end.checked_sub(*pkt.last()? as usize)?;
    }
    if start > end {
        return None;
    }
    Some((hdr, &pkt[start..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_header() {
        let mut p = vec![0x80, 0x80 | 26, 0x12, 0x34, 0, 0, 0x10, 0, 1, 2, 3, 4];
        p.extend_from_slice(b"hello");
        let (h, payload) = parse(&p).unwrap();
        assert!(h.marker);
        assert_eq!(h.payload_type, 26);
        assert_eq!(h.sequence, 0x1234);
        assert_eq!(h.timestamp, 0x1000);
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn strips_padding_and_csrc() {
        // version 2, padding, 1 CSRC
        let mut p = vec![0xA1, 26, 0, 1, 0, 0, 0, 1, 0, 0, 0, 9, 7, 7, 7, 7];
        p.extend_from_slice(b"abc");
        p.extend_from_slice(&[0, 0, 3]);
        let (_, payload) = parse(&p).unwrap();
        assert_eq!(payload, b"abc");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse(&[0u8; 5]).is_none());
        assert!(parse(&[0x40; 20]).is_none()); // version 1
    }
}
