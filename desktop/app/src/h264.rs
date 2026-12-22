//! RTP (RFC 6184) -> H.264 Annex-B access units, tuned for latency.
//!
//! No jitter buffer: a frame is emitted the moment its marker-bit packet arrives.
//! Any gap drops frames until the next IDR and asks the caller to send a PLI,
//! which is cheaper latency-wise than waiting for retransmissions.

const START: [u8; 4] = [0, 0, 0, 1];

#[derive(Debug, PartialEq, Eq)]
pub enum Push {
    /// Nothing complete yet.
    Pending,
    /// A complete access unit in Annex-B format.
    Frame { data: Vec<u8>, keyframe: bool, rtp_ts: u32 },
    /// Packet loss / corruption: request a keyframe (PLI).
    NeedKeyframe,
}

pub struct Assembler {
    buf: Vec<u8>,
    cur_ts: Option<u32>,
    next_seq: Option<u16>,
    broken: bool,
    has_idr: bool,
    in_fu: bool,
    waiting_keyframe: bool,
    pub stats: AssemblerStats,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AssemblerStats {
    pub packets: u64,
    pub lost: u64,
    pub frames: u64,
    pub dropped_frames: u64,
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256 * 1024),
            cur_ts: None,
            next_seq: None,
            broken: false,
            has_idr: false,
            in_fu: false,
            waiting_keyframe: true,
            stats: AssemblerStats::default(),
        }
    }

    fn reset_frame(&mut self, ts: u32) {
        if !self.buf.is_empty() {
            self.stats.dropped_frames += 1;
        }
        self.buf.clear();
        self.cur_ts = Some(ts);
        self.broken = false;
        self.has_idr = false;
        self.in_fu = false;
    }

    fn nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        if nal[0] & 0x1f == 5 {
            self.has_idr = true;
        }
        self.buf.extend_from_slice(&START);
        self.buf.extend_from_slice(nal);
    }

    pub fn push(&mut self, seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Push {
        self.stats.packets += 1;
        let mut lost = false;
        if let Some(expected) = self.next_seq {
            let diff = seq.wrapping_sub(expected) as i16;
            if diff < 0 {
                return Push::Pending; // late duplicate / reordered old packet
            }
            if diff > 0 {
                self.stats.lost += diff as u64;
                lost = true;
            }
        }
        self.next_seq = Some(seq.wrapping_add(1));

        if self.cur_ts != Some(ts) {
            self.reset_frame(ts);
        }
        if lost {
            self.broken = true;
            self.waiting_keyframe = true;
        }

        if !self.depacketize(payload) {
            self.broken = true;
            self.waiting_keyframe = true;
        }

        let mut result = if lost { Push::NeedKeyframe } else { Push::Pending };
        if marker {
            let complete = !self.broken && !self.in_fu && !self.buf.is_empty();
            if complete && (!self.waiting_keyframe || self.has_idr) {
                self.waiting_keyframe = false;
                self.stats.frames += 1;
                let data = std::mem::take(&mut self.buf);
                self.buf = Vec::with_capacity(data.capacity());
                result = Push::Frame { data, keyframe: self.has_idr, rtp_ts: ts };
            } else {
                self.stats.dropped_frames += 1;
                self.buf.clear();
                if self.waiting_keyframe && result == Push::Pending {
                    result = Push::NeedKeyframe;
                }
            }
            self.cur_ts = None;
            self.has_idr = false;
            self.in_fu = false;
            self.broken = false;
        }
        result
    }

    /// Returns false on malformed / unsupported payloads.
    fn depacketize(&mut self, p: &[u8]) -> bool {
        if p.is_empty() {
            return false;
        }
        match p[0] & 0x1f {
            1..=23 => {
                if self.in_fu {
                    return false;
                }
                self.nal(p);
                true
            }
            24 => {
                // STAP-A
                let mut i = 1;
                while i + 2 <= p.len() {
                    let n = u16::from_be_bytes([p[i], p[i + 1]]) as usize;
                    i += 2;
                    if n == 0 || i + n > p.len() {
                        return false;
                    }
                    self.nal(&p[i..i + n]);
                    i += n;
                }
                i == p.len()
            }
            28 => {
                // FU-A
                if p.len() < 2 {
                    return false;
                }
                let (ind, hdr) = (p[0], p[1]);
                let start = hdr & 0x80 != 0;
                let end = hdr & 0x40 != 0;
                if start {
                    if self.in_fu {
                        return false;
                    }
                    let nal_hdr = (ind & 0xe0) | (hdr & 0x1f);
                    if hdr & 0x1f == 5 {
                        self.has_idr = true;
                    }
                    self.buf.extend_from_slice(&START);
                    self.buf.push(nal_hdr);
                    self.in_fu = true;
                } else if !self.in_fu {
                    return false;
                }
                self.buf.extend_from_slice(&p[2..]);
                if end {
                    self.in_fu = false;
                }
                true
            }
            _ => false, // STAP-B, MTAP, FU-B: not used by browsers
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
/// Minimal RFC 6184 packetizer (single NAL + FU-A), used by tests and the
/// `--selftest` command to exercise the receive pipeline without a phone.
pub fn packetize(annexb: &[u8], mtu: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for nal in split_annexb(annexb) {
        if nal.len() <= mtu {
            out.push(nal.to_vec());
        } else {
            let ind = (nal[0] & 0xe0) | 28;
            let typ = nal[0] & 0x1f;
            let body = &nal[1..];
            let chunks: Vec<&[u8]> = body.chunks(mtu - 2).collect();
            for (i, c) in chunks.iter().enumerate() {
                let mut h = typ;
                if i == 0 {
                    h |= 0x80;
                }
                if i == chunks.len() - 1 {
                    h |= 0x40;
                }
                let mut pkt = vec![ind, h];
                pkt.extend_from_slice(c);
                out.push(pkt);
            }
        }
    }
    out
}

#[cfg_attr(not(test), allow(dead_code))]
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
    let mut nals = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = if k + 1 < starts.len() { starts[k + 1] - 3 } else { data.len() };
        while e > s && data[e - 1] == 0 {
            e -= 1; // strip trailing zero of a 4-byte start code
        }
        if e > s {
            nals.push(&data[s..e]);
        }
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(a: &mut Assembler, seq: &mut u16, ts: u32, au: &[u8]) -> Vec<Push> {
        let pkts = packetize(au, 1200);
        let n = pkts.len();
        pkts.into_iter()
            .enumerate()
            .map(|(i, p)| {
                let r = a.push(*seq, ts, i == n - 1, &p);
                *seq = seq.wrapping_add(1);
                r
            })
            .collect()
    }

    fn au(idr: bool, size: usize) -> Vec<u8> {
        let mut v = Vec::new();
        if idr {
            v.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f]);
            v.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        }
        v.extend_from_slice(&[0, 0, 0, 1, if idr { 0x65 } else { 0x41 }]);
        v.extend((0..size).map(|i| (i % 251) as u8 | 1));
        v
    }

    #[test]
    fn roundtrip_and_loss_recovery() {
        let mut a = Assembler::new();
        let mut seq = 65530u16; // exercise wrap-around
        // P-frame before any keyframe is dropped
        assert!(!feed(&mut a, &mut seq, 0, &au(false, 3000)).iter().any(|p| matches!(p, Push::Frame { .. })));
        let k = au(true, 5000);
        let r = feed(&mut a, &mut seq, 3000, &k);
        assert_eq!(r.last().unwrap(), &Push::Frame { data: k.clone(), keyframe: true, rtp_ts: 3000 });
        let p = au(false, 2500);
        assert!(matches!(feed(&mut a, &mut seq, 6000, &p).last().unwrap(), Push::Frame { keyframe: false, .. }));
        // lose one packet
        seq = seq.wrapping_add(1);
        let r = feed(&mut a, &mut seq, 9000, &au(false, 4000));
        assert_eq!(r[0], Push::NeedKeyframe);
        assert!(!r.iter().any(|p| matches!(p, Push::Frame { .. })));
        // following P-frames dropped until IDR
        assert!(!feed(&mut a, &mut seq, 12000, &au(false, 100)).iter().any(|p| matches!(p, Push::Frame { .. })));
        assert!(matches!(feed(&mut a, &mut seq, 15000, &au(true, 100)).last().unwrap(), Push::Frame { keyframe: true, .. }));
    }

    #[test]
    fn stap_a() {
        let mut a = Assembler::new();
        let sps = [0x67u8, 0x42, 0xe0, 0x1f];
        let pps = [0x68u8, 0xce, 0x3c, 0x80];
        let mut stap = vec![24u8];
        for n in [&sps[..], &pps[..]] {
            stap.extend_from_slice(&(n.len() as u16).to_be_bytes());
            stap.extend_from_slice(n);
        }
        assert_eq!(a.push(1, 90, false, &stap), Push::Pending);
        match a.push(2, 90, true, &[0x65, 1, 2, 3]) {
            Push::Frame { data, keyframe, .. } => {
                assert!(keyframe);
                assert_eq!(split_annexb(&data), vec![&sps[..], &pps[..], &[0x65, 1, 2, 3][..]]);
            }
            other => panic!("{other:?}"),
        }
    }
}
