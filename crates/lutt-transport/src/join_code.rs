//! 6-character Crockford Base32 room join codes (`lutt_join_code`).
//!
//! Alphabet: `0123456789ABCDEFGHJKMNPQRSTVWXYZ` (excludes `I`, `L`, `O`, `U`).
//! Normalization maps `I`/`L` -> `1`, `O` -> `0`, strips spaces/hyphens, uppercases,
//! and enforces an exact 6-character length.

use rand::RngCore;

/// Exact Crockford Base32 encoding alphabet (32 characters, no I/L/O/U).
pub const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Fixed room code length (30 bits of entropy -> ~1.07 billion codes).
pub const JOIN_CODE_LEN: usize = 6;

/// Generates a random 6-character Crockford Base32 join code using OS randomness.
pub fn generate_join_code() -> String {
    let mut bytes = [0u8; JOIN_CODE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(JOIN_CODE_LEN);
    for b in bytes {
        out.push(CROCKFORD_ALPHABET[(b & 0x1F) as usize] as char);
    }
    out
}

/// Normalizes a user-typed join code to canonical 6-char uppercase Crockford Base32.
///
/// Accepts optional spaces or hyphens (e.g. `"x7k-9m2"`, `"ol1 234"` -> `"011234"`),
/// rejects `U` and any non-alphanumeric symbol, and requires exactly 6 decoded characters.
pub fn normalize_join_code(input: &str) -> Option<String> {
    let mut out = String::with_capacity(JOIN_CODE_LEN);
    for ch in input.trim().chars() {
        if ch == '-' || ch.is_ascii_whitespace() {
            continue;
        }
        let mapped = match ch.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c if CROCKFORD_ALPHABET.contains(&(c as u8)) => c,
            _ => return None,
        };
        if out.len() >= JOIN_CODE_LEN {
            return None;
        }
        out.push(mapped);
    }
    if out.len() == JOIN_CODE_LEN {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_codes_are_valid_crockford_len_6() {
        for _ in 0..64 {
            let code = generate_join_code();
            assert_eq!(code.len(), JOIN_CODE_LEN);
            assert_eq!(normalize_join_code(&code).as_deref(), Some(code.as_str()));
            assert!(!code.contains(['I', 'L', 'O', 'U']));
        }
    }

    #[test]
    fn normalize_maps_ambiguous_chars_and_rejects_invalid() {
        assert_eq!(normalize_join_code("x7k-9m2").as_deref(), Some("X7K9M2"));
        assert_eq!(normalize_join_code(" oLi 10z ").as_deref(), Some("01110Z"));
        assert_eq!(normalize_join_code("ABC12"), None);
        assert_eq!(normalize_join_code("ABC1234"), None);
        assert_eq!(normalize_join_code("ABU123"), None);
        assert_eq!(normalize_join_code("AB!123"), None);
    }
}
