//! End-to-end encrypted signaling channel (AES-256-GCM).
//!
//! Wire format of one sealed message (then base64url):
//! `u64_be(counter) || AES-GCM(ciphertext || tag)`
//! nonce = `u32_be(sender_role) || u64_be(counter)`, sender_role: host = 1, phone = 2
//! AAD   = `"LensBridge/v1" || sid`
//! Counters start at 1 and must strictly increase (replay / reorder protection).
use crate::{b64, pake::SessionKeys, Error, Result};
use aes_gcm::{aead::Aead, aead::Payload, Aes256Gcm, KeyInit, Nonce};

pub const AAD_PREFIX: &[u8] = b"LensBridge/v1";
const ROLE_HOST: u32 = 1;
const ROLE_PHONE: u32 = 2;

pub struct SecureChannel {
    send: Aes256Gcm,
    recv: Aes256Gcm,
    aad: Vec<u8>,
    my_role: u32,
    peer_role: u32,
    send_ctr: u64,
    recv_last: u64,
}

fn nonce(role: u32, ctr: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&role.to_be_bytes());
    n[4..].copy_from_slice(&ctr.to_be_bytes());
    n
}

impl SecureChannel {
    pub fn new(keys: &SessionKeys) -> Self {
        let (my_role, peer_role) = if keys.is_host { (ROLE_HOST, ROLE_PHONE) } else { (ROLE_PHONE, ROLE_HOST) };
        let mut aad = AAD_PREFIX.to_vec();
        aad.extend_from_slice(&keys.sid);
        Self {
            send: Aes256Gcm::new_from_slice(&keys.send_key).expect("32-byte key"),
            recv: Aes256Gcm::new_from_slice(&keys.recv_key).expect("32-byte key"),
            aad,
            my_role,
            peer_role,
            send_ctr: 0,
            recv_last: 0,
        }
    }

    pub fn seal(&mut self, plaintext: &[u8]) -> Result<String> {
        self.send_ctr = self.send_ctr.checked_add(1).ok_or(Error::State("counter exhausted"))?;
        let n = nonce(self.my_role, self.send_ctr);
        let ct = self
            .send
            .encrypt(&Nonce::from(n), Payload { msg: plaintext, aad: &self.aad })
            .map_err(|_| Error::State("encrypt"))?;
        let mut out = Vec::with_capacity(8 + ct.len());
        out.extend_from_slice(&self.send_ctr.to_be_bytes());
        out.extend_from_slice(&ct);
        Ok(b64::enc(&out))
    }

    pub fn open(&mut self, sealed: &str) -> Result<Vec<u8>> {
        let raw = b64::dec(sealed)?;
        if raw.len() < 8 + 16 {
            return Err(Error::Encoding);
        }
        let ctr = u64::from_be_bytes(raw[..8].try_into().unwrap());
        if ctr <= self.recv_last {
            return Err(Error::Replay);
        }
        let n = nonce(self.peer_role, ctr);
        let pt = self
            .recv
            .decrypt(&Nonce::from(n), Payload { msg: &raw[8..], aad: &self.aad })
            .map_err(|_| Error::AuthFailed)?;
        self.recv_last = ctr;
        Ok(pt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pake::{HostPake, PhonePake};

    fn pair() -> (SecureChannel, SecureChannel) {
        let (h, m1) = HostPake::start("ABCDEF", "000000").unwrap();
        let (p, m2) = PhonePake::respond("ABCDEF", "000000", &m1).unwrap();
        let (hk, m3) = h.finish(&m2).unwrap();
        let pk = p.finish(&m3).unwrap();
        (SecureChannel::new(&hk), SecureChannel::new(&pk))
    }

    #[test]
    fn both_directions_and_replay() {
        let (mut h, mut p) = pair();
        let s1 = h.seal(b"hello phone").unwrap();
        assert_eq!(p.open(&s1).unwrap(), b"hello phone");
        assert_eq!(p.open(&s1).err(), Some(Error::Replay));
        let s2 = p.seal(b"hello host").unwrap();
        assert_eq!(h.open(&s2).unwrap(), b"hello host");
        // a message reflected back to its sender must not decrypt
        let s3 = h.seal(b"x").unwrap();
        assert!(h.open(&s3).is_err());
    }

    #[test]
    fn tamper_detected() {
        let (mut h, mut p) = pair();
        let s = h.seal(b"offer").unwrap();
        let mut raw = b64::dec(&s).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert_eq!(p.open(&b64::enc(&raw)).err(), Some(Error::AuthFailed));
    }
}
