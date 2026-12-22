//! Base64url without padding – the encoding used for every binary field on the wire.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

pub fn enc(b: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(b)
}

pub fn dec(s: &str) -> crate::Result<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s).map_err(|_| crate::Error::Encoding)
}

pub fn dec_fixed<const N: usize>(s: &str) -> crate::Result<[u8; N]> {
    dec(s)?.try_into().map_err(|_| crate::Error::Encoding)
}
