//! LensBridge wire protocol.
//!
//! * [`pake`]    – CPace-style balanced PAKE over ristretto255, bound to (code, PIN).
//! * [`channel`] – AES-256-GCM channel keyed by the PAKE output, with replay protection.
//! * [`signal`]  – JSON messages: outer (seen by the server) and inner (end-to-end encrypted).
//! * [`codes`]   – generation / normalisation of pairing codes and PINs.
//!
//! The exact byte-level specification lives in `docs/PROTOCOL.md`; the browser
//! implementation in `web/js/pake.js` must stay byte-for-byte compatible with it.
//! `tests/interop` checks this against Node.js.

pub mod b64;
#[cfg(feature = "crypto")]
pub mod channel;
pub mod codes;
#[cfg(feature = "crypto")]
pub mod pake;
pub mod signal;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid encoding")]
    Encoding,
    #[error("invalid group element")]
    BadPoint,
    #[error("authentication failed (wrong PIN or tampered message)")]
    AuthFailed,
    #[error("message replayed or out of order")]
    Replay,
    #[error("random number generator failure")]
    Rng,
    #[error("protocol state error: {0}")]
    State(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|_| Error::Rng)?;
    Ok(b)
}
