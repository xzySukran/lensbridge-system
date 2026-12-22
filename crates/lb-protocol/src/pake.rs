//! CPace-style PAKE over ristretto255.
//!
//! Why a PAKE: the PIN has only 20 bits of entropy. If we simply derived an
//! encryption key from it, a malicious relay server could record one session
//! and brute-force the PIN offline in seconds. With a PAKE, every PIN guess
//! needs a live protocol run against the PC app, which locks the code after a
//! few failures. The signaling server never learns the PIN and cannot sit in
//! the middle, because the WebRTC DTLS fingerprints travel inside the channel
//! keyed by this exchange.
//!
//! ```text
//!  lp(x)  = u16_be(len(x)) || x
//!  G      = ristretto255::from_uniform_bytes(SHA-512(lp(DSI_G) || lp(code) || lp(pin) || lp(sid)))
//!  host : a <- random scalar, A = a*G           --- pake1 {sid, A} --->
//!  phone: b <- random scalar, B = b*G, K = b*A   <--- pake2 {B, tagP} ---
//!  host : K = a*B, verify tagP                   --- pake3 {tagH}     --->
//!  ISK    = SHA-512(lp(DSI_ISK) || lp(sid) || lp(K) || lp(A) || lp(B))
//!  k(lbl) = HMAC-SHA256(ISK, lbl)
//!  tagP   = HMAC-SHA256(k("confirm phone"), "phone" || A || B)
//!  tagH   = HMAC-SHA256(k("confirm host"),  "host"  || A || B)
//! ```
use crate::{b64, Error, Result};
use curve25519_dalek::{
    ristretto::{CompressedRistretto, RistrettoPoint},
    scalar::Scalar,
    traits::Identity,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use zeroize::Zeroize;

pub const DSI_G: &[u8] = b"LensBridge/CPace/v1/G";
pub const DSI_ISK: &[u8] = b"LensBridge/CPace/v1/ISK";
pub const SID_LEN: usize = 16;

pub const LABEL_CONFIRM_HOST: &[u8] = b"confirm host";
pub const LABEL_CONFIRM_PHONE: &[u8] = b"confirm phone";
pub const LABEL_ENC_HOST_TO_PHONE: &[u8] = b"enc host->phone";
pub const LABEL_ENC_PHONE_TO_HOST: &[u8] = b"enc phone->host";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pake1 {
    pub sid: String,
    #[serde(rename = "A")]
    pub a: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pake2 {
    #[serde(rename = "B")]
    pub b: String,
    pub tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pake3 {
    pub tag: String,
}

/// Output of a successful exchange, from the point of view of one side.
#[derive(Clone)]
pub struct SessionKeys {
    pub sid: [u8; SID_LEN],
    pub send_key: [u8; 32],
    pub recv_key: [u8; 32],
    pub is_host: bool,
}

impl Drop for SessionKeys {
    fn drop(&mut self) {
        self.send_key.zeroize();
        self.recv_key.zeroize();
    }
}

fn lp(h: &mut impl Digest, x: &[u8]) {
    h.update((x.len() as u16).to_be_bytes());
    h.update(x);
}

pub fn generator(code: &str, pin: &str, sid: &[u8]) -> RistrettoPoint {
    let mut h = Sha512::new();
    lp(&mut h, DSI_G);
    lp(&mut h, code.as_bytes());
    lp(&mut h, pin.as_bytes());
    lp(&mut h, sid);
    let out: [u8; 64] = h.finalize().into();
    RistrettoPoint::from_uniform_bytes(&out)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

fn verify_tag(expected: &[u8; 32], got: &[u8]) -> Result<()> {
    // constant-time comparison
    if got.len() != 32 {
        return Err(Error::AuthFailed);
    }
    let diff = expected.iter().zip(got).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff == 0 {
        Ok(())
    } else {
        Err(Error::AuthFailed)
    }
}

fn decode_point(s: &str) -> Result<(RistrettoPoint, [u8; 32])> {
    let bytes: [u8; 32] = b64::dec_fixed(s)?;
    let p = CompressedRistretto(bytes).decompress().ok_or(Error::BadPoint)?;
    if p == RistrettoPoint::identity() {
        return Err(Error::BadPoint);
    }
    Ok((p, bytes))
}

struct Derived {
    confirm_host: [u8; 32],
    confirm_phone: [u8; 32],
    h2p: [u8; 32],
    p2h: [u8; 32],
}

impl Drop for Derived {
    fn drop(&mut self) {
        self.confirm_host.zeroize();
        self.confirm_phone.zeroize();
        self.h2p.zeroize();
        self.p2h.zeroize();
    }
}

fn derive(sid: &[u8], k: &RistrettoPoint, a: &[u8; 32], b: &[u8; 32]) -> Result<Derived> {
    if *k == RistrettoPoint::identity() {
        return Err(Error::BadPoint);
    }
    let mut kb = k.compress().to_bytes();
    let mut h = Sha512::new();
    lp(&mut h, DSI_ISK);
    lp(&mut h, sid);
    lp(&mut h, &kb);
    lp(&mut h, a);
    lp(&mut h, b);
    let mut isk: [u8; 64] = h.finalize().into();
    let d = Derived {
        confirm_host: hmac(&isk, &[LABEL_CONFIRM_HOST]),
        confirm_phone: hmac(&isk, &[LABEL_CONFIRM_PHONE]),
        h2p: hmac(&isk, &[LABEL_ENC_HOST_TO_PHONE]),
        p2h: hmac(&isk, &[LABEL_ENC_PHONE_TO_HOST]),
    };
    isk.zeroize();
    kb.zeroize();
    Ok(d)
}

fn random_scalar() -> Result<Scalar> {
    let mut wide = crate::random_bytes::<64>()?;
    let s = Scalar::from_bytes_mod_order_wide(&wide);
    wide.zeroize();
    Ok(s)
}

// ---------------------------------------------------------------------------
// Host (PC app)
// ---------------------------------------------------------------------------

pub struct HostPake {
    sid: [u8; SID_LEN],
    secret: Scalar,
    a_bytes: [u8; 32],
}

impl HostPake {
    /// `code` and `pin` must already be normalised (see [`crate::codes`]).
    pub fn start(code: &str, pin: &str) -> Result<(Self, Pake1)> {
        let sid = crate::random_bytes::<SID_LEN>()?;
        Self::start_with(code, pin, sid, random_scalar()?)
    }

    #[doc(hidden)]
    pub fn start_with(code: &str, pin: &str, sid: [u8; SID_LEN], secret: Scalar) -> Result<(Self, Pake1)> {
        let g = generator(code, pin, &sid);
        let a_bytes = (secret * g).compress().to_bytes();
        let msg = Pake1 { sid: b64::enc(&sid), a: b64::enc(&a_bytes) };
        Ok((Self { sid, secret, a_bytes }, msg))
    }

    pub fn finish(self, m: &Pake2) -> Result<(SessionKeys, Pake3)> {
        let (b, b_bytes) = decode_point(&m.b)?;
        let k = self.secret * b;
        let d = derive(&self.sid, &k, &self.a_bytes, &b_bytes)?;
        let expected = hmac(&d.confirm_phone, &[b"phone", &self.a_bytes, &b_bytes]);
        verify_tag(&expected, &b64::dec(&m.tag)?)?;
        let tag_h = hmac(&d.confirm_host, &[b"host", &self.a_bytes, &b_bytes]);
        Ok((
            SessionKeys { sid: self.sid, send_key: d.h2p, recv_key: d.p2h, is_host: true },
            Pake3 { tag: b64::enc(&tag_h) },
        ))
    }
}

impl Drop for HostPake {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

// ---------------------------------------------------------------------------
// Phone (implemented in JS in production; Rust version used for tests/tools)
// ---------------------------------------------------------------------------

pub struct PhonePake {
    keys: SessionKeys,
    expected_host_tag: [u8; 32],
}

impl PhonePake {
    pub fn respond(code: &str, pin: &str, m: &Pake1) -> Result<(Self, Pake2)> {
        Self::respond_with(code, pin, m, random_scalar()?)
    }

    #[doc(hidden)]
    pub fn respond_with(code: &str, pin: &str, m: &Pake1, mut secret: Scalar) -> Result<(Self, Pake2)> {
        let sid: [u8; SID_LEN] = b64::dec_fixed(&m.sid)?;
        let (a, a_bytes) = decode_point(&m.a)?;
        let g = generator(code, pin, &sid);
        let b_bytes = (secret * g).compress().to_bytes();
        let k = secret * a;
        secret.zeroize();
        let d = derive(&sid, &k, &a_bytes, &b_bytes)?;
        let tag_p = hmac(&d.confirm_phone, &[b"phone", &a_bytes, &b_bytes]);
        let expected_host_tag = hmac(&d.confirm_host, &[b"host", &a_bytes, &b_bytes]);
        Ok((
            Self {
                keys: SessionKeys { sid, send_key: d.p2h, recv_key: d.h2p, is_host: false },
                expected_host_tag,
            },
            Pake2 { b: b64::enc(&b_bytes), tag: b64::enc(&tag_p) },
        ))
    }

    pub fn finish(self, m: &Pake3) -> Result<SessionKeys> {
        verify_tag(&self.expected_host_tag, &b64::dec(&m.tag)?)?;
        Ok(self.keys.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_pin_agrees() {
        let (h, m1) = HostPake::start("K7M2QX", "123456").unwrap();
        let (p, m2) = PhonePake::respond("K7M2QX", "123456", &m1).unwrap();
        let (hk, m3) = h.finish(&m2).unwrap();
        let pk = p.finish(&m3).unwrap();
        assert_eq!(hk.send_key, pk.recv_key);
        assert_eq!(hk.recv_key, pk.send_key);
        assert_ne!(hk.send_key, hk.recv_key);
    }

    #[test]
    fn wrong_pin_fails_at_host() {
        let (h, m1) = HostPake::start("K7M2QX", "123456").unwrap();
        let (_p, m2) = PhonePake::respond("K7M2QX", "123457", &m1).unwrap();
        assert_eq!(h.finish(&m2).err(), Some(Error::AuthFailed));
    }

    #[test]
    fn wrong_code_fails() {
        let (h, m1) = HostPake::start("K7M2QX", "123456").unwrap();
        let (_p, m2) = PhonePake::respond("K7M2QY", "123456", &m1).unwrap();
        assert!(h.finish(&m2).is_err());
    }

    #[test]
    fn rejects_identity_point() {
        let (h, _m1) = HostPake::start("K7M2QX", "123456").unwrap();
        let bad = Pake2 { b: b64::enc(&[0u8; 32]), tag: b64::enc(&[0u8; 32]) };
        assert_eq!(h.finish(&bad).err(), Some(Error::BadPoint));
    }

    #[test]
    fn forged_host_tag_rejected_by_phone() {
        let (_h, m1) = HostPake::start("K7M2QX", "123456").unwrap();
        let (p, _m2) = PhonePake::respond("K7M2QX", "123456", &m1).unwrap();
        assert!(p.finish(&Pake3 { tag: b64::enc(&[7u8; 32]) }).is_err());
    }
}
