//! Prints a deterministic transcript used by tests/interop/vectors.test.mjs
//! to prove the JS (browser) implementation is byte-compatible with Rust.
use curve25519_dalek::scalar::Scalar;
use lb_protocol::{b64, channel::SecureChannel, pake::*};

fn main() {
    let code = "K7M2QX";
    let pin = "042917";
    let sid = [0x11u8; SID_LEN];
    let a_wide: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
    let b_wide: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(5));
    let (host, m1) = HostPake::start_with(code, pin, sid, Scalar::from_bytes_mod_order_wide(&a_wide)).unwrap();
    let (phone, m2) = PhonePake::respond_with(code, pin, &m1, Scalar::from_bytes_mod_order_wide(&b_wide)).unwrap();
    let (hk, m3) = host.finish(&m2).unwrap();
    let pk = phone.finish(&m3).unwrap();
    let mut hc = SecureChannel::new(&hk);
    let mut pc = SecureChannel::new(&pk);
    let h2p_plain = r#"{"type":"answer","sdp":"v=0"}"#;
    let p2h_plain = r#"{"type":"offer","sdp":"v=0"}"#;
    let h2p = hc.seal(h2p_plain.as_bytes()).unwrap();
    let p2h = pc.seal(p2h_plain.as_bytes()).unwrap();
    let g = generator(code, pin, &sid).compress().to_bytes();
    println!(
        "{}",
        serde_json::json!({
            "code": code, "pin": pin, "b_wide": b64::enc(&b_wide), "generator": b64::enc(&g),
            "pake1": m1, "pake2": m2, "pake3": m3,
            "h2p_sealed": h2p, "h2p_plain": h2p_plain,
            "p2h_sealed": p2h, "p2h_plain": p2h_plain,
        })
    );
}
