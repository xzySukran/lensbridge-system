//! Pairing codes (public, chosen by the server) and PINs (secret, chosen by the PC app).

/// 32 symbols, no 0/O/1/I to avoid confusion when typing on a phone.
pub const CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
pub const CODE_LEN: usize = 6;
pub const PIN_LEN: usize = 6;

/// Random pairing code, e.g. `K7M2QX`.
pub fn generate_code() -> crate::Result<String> {
    let raw = crate::random_bytes::<CODE_LEN>()?;
    // 32 symbols -> masking with 31 is unbiased.
    Ok(raw.iter().map(|b| CODE_ALPHABET[(b & 31) as usize] as char).collect())
}

/// Uniform 6-digit PIN (rejection sampling, no modulo bias).
pub fn generate_pin() -> crate::Result<String> {
    const LIMIT: u32 = u32::MAX - (u32::MAX % 1_000_000);
    loop {
        let v = u32::from_be_bytes(crate::random_bytes::<4>()?);
        if v < LIMIT {
            return Ok(format!("{:06}", v % 1_000_000));
        }
    }
}

/// Upper-case, drop separators. Returns `None` if the result is not a valid code.
pub fn normalize_code(input: &str) -> Option<String> {
    let s: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (s.len() == CODE_LEN && s.bytes().all(|b| CODE_ALPHABET.contains(&b))).then_some(s)
}

/// Digits only, exactly [`PIN_LEN`].
pub fn normalize_pin(input: &str) -> Option<String> {
    let s: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    (s.len() == PIN_LEN && s.bytes().all(|b| b.is_ascii_digit())).then_some(s)
}

/// `K7M2QX` -> `K7M-2QX` for display.
pub fn pretty_code(code: &str) -> String {
    if code.len() == CODE_LEN {
        format!("{}-{}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

/// `123456` -> `123 456` for display.
pub fn pretty_pin(pin: &str) -> String {
    if pin.len() == PIN_LEN {
        format!("{} {}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        for _ in 0..200 {
            let c = generate_code().unwrap();
            assert_eq!(normalize_code(&pretty_code(&c).to_lowercase()).unwrap(), c);
            let p = generate_pin().unwrap();
            assert_eq!(normalize_pin(&pretty_pin(&p)).unwrap(), p);
        }
        assert!(normalize_code("ABC10O").is_none());
        assert!(normalize_pin("12345").is_none());
    }
}
