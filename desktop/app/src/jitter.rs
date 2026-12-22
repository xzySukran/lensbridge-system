//! Minimal RTP reorder buffer.
//!
//! In-order packets pass straight through (zero added latency). When a gap
//! appears we hold later packets for at most `max_wait`, giving a NACK
//! retransmission or a reordered packet the chance to arrive; after that the
//! gap is skipped and the H.264 assembler requests a keyframe.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub struct Pkt {
    pub seq: u16,
    pub ts: u32,
    pub marker: bool,
    pub payload: bytes::Bytes,
}

pub struct ReorderBuffer {
    next: Option<u16>,
    held: HashMap<u16, Pkt>,
    gap_since: Option<Instant>,
    pub max_wait: Duration,
    max_held: usize,
}

impl ReorderBuffer {
    pub fn new(max_wait: Duration) -> Self {
        Self { next: None, held: HashMap::new(), gap_since: None, max_wait, max_held: 1024 }
    }

    pub fn has_gap(&self) -> bool {
        self.gap_since.is_some()
    }

    pub fn push(&mut self, p: Pkt, now: Instant, out: &mut Vec<Pkt>) {
        let next = *self.next.get_or_insert(p.seq);
        let diff = p.seq.wrapping_sub(next) as i16;
        if diff < 0 {
            return; // already released or skipped
        }
        if diff as usize > self.max_held {
            // stream jumped (e.g. sender restart): start over
            self.held.clear();
            self.next = Some(p.seq);
            self.gap_since = None;
        }
        self.held.insert(p.seq, p);
        self.release(out);
        self.update_gap(now);
    }

    /// Call periodically while [`has_gap`](Self::has_gap) is true.
    pub fn poll(&mut self, now: Instant, out: &mut Vec<Pkt>) {
        if let Some(t) = self.gap_since {
            if now.duration_since(t) >= self.max_wait {
                // skip to the oldest held packet
                if let Some(base) = self.next {
                    if let Some(&oldest) = self.held.keys().min_by_key(|s| s.wrapping_sub(base)) {
                        self.next = Some(oldest);
                    }
                }
                self.gap_since = None;
                self.release(out);
                self.update_gap(now);
            }
        }
    }

    fn release(&mut self, out: &mut Vec<Pkt>) {
        while let Some(n) = self.next {
            match self.held.remove(&n) {
                Some(p) => {
                    out.push(p);
                    self.next = Some(n.wrapping_add(1));
                }
                None => break,
            }
        }
    }

    fn update_gap(&mut self, now: Instant) {
        if self.held.is_empty() {
            self.gap_since = None;
        } else if self.gap_since.is_none() {
            self.gap_since = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(seq: u16) -> Pkt {
        Pkt { seq, ts: 0, marker: false, payload: bytes::Bytes::new() }
    }

    #[test]
    fn reorders_and_skips() {
        let t0 = Instant::now();
        let mut b = ReorderBuffer::new(Duration::from_millis(50));
        let mut out = Vec::new();
        b.push(pkt(65534), t0, &mut out);
        b.push(pkt(0), t0, &mut out); // 65535 missing
        assert_eq!(out.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![65534]);
        assert!(b.has_gap());
        b.push(pkt(65535), t0, &mut out); // arrives late but in time
        assert_eq!(out.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![65534, 65535, 0]);
        assert!(!b.has_gap());
        out.clear();
        b.push(pkt(3), t0, &mut out); // 1,2 lost for good
        b.poll(t0 + Duration::from_millis(10), &mut out);
        assert!(out.is_empty());
        b.poll(t0 + Duration::from_millis(60), &mut out);
        assert_eq!(out.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![3]);
        out.clear();
        b.push(pkt(2), t0, &mut out); // too late, dropped
        b.push(pkt(4), t0, &mut out);
        assert_eq!(out.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![4]);
    }
}
