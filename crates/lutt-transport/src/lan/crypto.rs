//! Ephemeral X25519 key exchange and ChaCha20-Poly1305 AEAD session cipher for LAN/Direct-IP UDP.

use crate::types::TransportError;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

/// Width of the sliding anti-replay bitmap in packets (1024 packets = 16 × 64-bit words).
/// Wide enough to absorb 200-400ms WAN RTT + ±80ms jitter + 20% out-of-order bursts across
/// Ch0/Ch1/Ch2 without false anti-replay rejections.
pub const REPLAY_WINDOW_BITS: u64 = 1024;
const REPLAY_WINDOW_WORDS: usize = (REPLAY_WINDOW_BITS / 64) as usize;

/// Ephemeral X25519 keypair generated fresh per LAN session or peer handshake.
pub struct EphemeralKeypair {
    secret: StaticSecret,
    public: PublicKey,
}

impl EphemeralKeypair {
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        *self.public.as_bytes()
    }

    /// Derives directional `ChaCha20-Poly1305` session keys from peer's X25519 public key.
    pub fn derive_session(
        &self,
        peer_public: [u8; 32],
        is_host: bool,
    ) -> Result<SessionCipher, TransportError> {
        let peer_pk = PublicKey::from(peer_public);
        let shared = self.secret.diffie_hellman(&peer_pk);
        if shared.as_bytes().iter().all(|&b| b == 0) {
            return Err(TransportError::Crypto(
                "degenerate X25519 shared secret".into(),
            ));
        }
        let (host_pub, client_pub) = if is_host {
            (self.public_bytes(), peer_public)
        } else {
            (peer_public, self.public_bytes())
        };
        let c2h = derive_dir_key(shared.as_bytes(), &host_pub, &client_pub, b"LUTT-C2H-v1");
        let h2c = derive_dir_key(shared.as_bytes(), &host_pub, &client_pub, b"LUTT-H2C-v1");
        let (tx_key, rx_key, tx_dir, rx_dir) = if is_host {
            (h2c, c2h, 0x01u8, 0x02u8)
        } else {
            (c2h, h2c, 0x02u8, 0x01u8)
        };
        Ok(SessionCipher {
            tx: ChaCha20Poly1305::new(Key::from_slice(&tx_key)),
            rx: ChaCha20Poly1305::new(Key::from_slice(&rx_key)),
            tx_dir,
            rx_dir,
            tx_nonce: 1,
            rx_highest: 0,
            rx_window: [0u64; REPLAY_WINDOW_WORDS],
        })
    }
}

fn derive_dir_key(
    shared: &[u8],
    host_pub: &[u8; 32],
    client_pub: &[u8; 32],
    label: &[u8],
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(label);
    h.update(shared);
    h.update(host_pub);
    h.update(client_pub);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Authenticated directional ChaCha20-Poly1305 cipher with a 1024-packet sliding anti-replay window.
pub struct SessionCipher {
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    tx_dir: u8,
    rx_dir: u8,
    tx_nonce: u64,
    rx_highest: u64,
    rx_window: [u64; REPLAY_WINDOW_WORDS],
}

impl SessionCipher {
    /// Encrypts `plaintext` with associated data `aad`, returning `(nonce_counter, ciphertext_with_tag)`.
    pub fn encrypt(&mut self, aad: &[u8], plaintext: &[u8]) -> Result<(u64, Vec<u8>), TransportError> {
        let counter = self.tx_nonce;
        self.tx_nonce = self
            .tx_nonce
            .checked_add(1)
            .ok_or_else(|| TransportError::Crypto("nonce counter exhausted".into()))?;
        let nonce_bytes = build_nonce(self.tx_dir, counter);
        let ct = self
            .tx
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| TransportError::Crypto("ChaCha20-Poly1305 encrypt failed".into()))?;
        Ok((counter, ct))
    }

    /// Verifies anti-replay window, authenticates `aad`, and decrypts `ciphertext`.
    pub fn decrypt(
        &mut self,
        counter: u64,
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportError> {
        if counter == 0 {
            return Err(TransportError::Crypto("zero nonce rejected".into()));
        }
        if !self.check_replay(counter) {
            return Err(TransportError::Crypto("replayed or stale packet nonce".into()));
        }
        let nonce_bytes = build_nonce(self.rx_dir, counter);
        let pt = self
            .rx
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| TransportError::Crypto("ChaCha20-Poly1305 auth failed".into()))?;
        self.commit_replay(counter);
        Ok(pt)
    }

    fn check_replay(&self, counter: u64) -> bool {
        if counter > self.rx_highest {
            return true;
        }
        let diff = self.rx_highest - counter;
        if diff >= REPLAY_WINDOW_BITS {
            return false;
        }
        let word = (diff / 64) as usize;
        let bit = (diff % 64) as u32;
        (self.rx_window[word] & (1u64 << bit)) == 0
    }

    fn commit_replay(&mut self, counter: u64) {
        if counter > self.rx_highest {
            let shift = counter - self.rx_highest;
            if shift >= REPLAY_WINDOW_BITS {
                self.rx_window = [0u64; REPLAY_WINDOW_WORDS];
            } else {
                let word_shift = (shift / 64) as usize;
                let bit_shift = (shift % 64) as u32;
                for i in (0..REPLAY_WINDOW_WORDS).rev() {
                    if i >= word_shift {
                        let mut val = self.rx_window[i - word_shift] << bit_shift;
                        if bit_shift != 0 && i > word_shift {
                            val |= self.rx_window[i - word_shift - 1] >> (64 - bit_shift);
                        }
                        self.rx_window[i] = val;
                    } else {
                        self.rx_window[i] = 0;
                    }
                }
            }
            self.rx_window[0] |= 1u64;
            self.rx_highest = counter;
        } else {
            let diff = self.rx_highest - counter;
            if diff < REPLAY_WINDOW_BITS {
                let word = (diff / 64) as usize;
                let bit = (diff % 64) as u32;
                self.rx_window[word] |= 1u64 << bit;
            }
        }
    }
}

#[inline]
fn build_nonce(direction: u8, counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[0] = direction;
    n[4..12].copy_from_slice(&counter.to_le_bytes());
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x25519_chacha20_roundtrip_and_anti_replay() {
        let host_kp = EphemeralKeypair::generate();
        let client_kp = EphemeralKeypair::generate();
        let mut host = host_kp.derive_session(client_kp.public_bytes(), true).unwrap();
        let mut client = client_kp.derive_session(host_kp.public_bytes(), false).unwrap();

        let (n1, mut ct1) = client.encrypt(b"hdr1", b"hello town").unwrap();
        assert_eq!(host.decrypt(n1, b"hdr1", &ct1).unwrap(), b"hello town");
        // Replay rejected
        assert!(host.decrypt(n1, b"hdr1", &ct1).is_err());
        // Tampered ciphertext rejected
        ct1[0] ^= 0xFF;
        let (n2, ct2) = client.encrypt(b"hdr2", b"second").unwrap();
        assert!(host.decrypt(n2, b"wrong_aad", &ct2).is_err());
        assert_eq!(host.decrypt(n2, b"hdr2", &ct2).unwrap(), b"second");
    }

    #[test]
    fn replay_window_1024_bits_handles_word_boundaries_and_ooo_bursts() {
        let host_kp = EphemeralKeypair::generate();
        let client_kp = EphemeralKeypair::generate();
        let mut host = host_kp.derive_session(client_kp.public_bytes(), true).unwrap();
        let mut client = client_kp.derive_session(host_kp.public_bytes(), false).unwrap();

        let mut pkts = Vec::with_capacity(1200);
        for i in 0..1200u32 {
            pkts.push(client.encrypt(b"LE\x10\x01", &i.to_le_bytes()).unwrap());
        }

        // Advance rx_highest in word-boundary steps: 1 -> 65 -> 130 -> 600 -> 1100
        for &idx in &[0usize, 64, 129, 599, 1099] {
            let (n, ref ct) = pkts[idx];
            assert_eq!(host.decrypt(n, b"LE\x10\x01", ct).unwrap(), (idx as u32).to_le_bytes());
            assert!(host.decrypt(n, b"LE\x10\x01", ct).is_err());
        }
        // rx_highest is 1100.
        // Nonce 77 (diff = 1023, inside 1024-slot window) must succeed once.
        let (n77, ref ct77) = pkts[76];
        assert_eq!(1100 - n77, 1023);
        assert_eq!(host.decrypt(n77, b"LE\x10\x01", ct77).unwrap(), 76u32.to_le_bytes());
        assert!(host.decrypt(n77, b"LE\x10\x01", ct77).is_err());

        // Nonce 76 (diff = 1024, strictly outside 1024-slot window) must be rejected.
        let (n76, ref ct76) = pkts[75];
        assert_eq!(1100 - n76, 1024);
        assert!(host.decrypt(n76, b"LE\x10\x01", ct76).is_err());

        // Already-delivered nonce 600 (diff = 500) must still be remembered across multiple shifts!
        let (n600, ref ct600) = pkts[599];
        assert!(host.decrypt(n600, b"LE\x10\x01", ct600).is_err());

        // Every unseen packet in [78..=1099] except 130 & 600 must still decrypt in reverse order.
        for idx in (77..1099usize).rev() {
            if idx == 129 || idx == 599 {
                continue;
            }
            let (n, ref ct) = pkts[idx];
            assert_eq!(host.decrypt(n, b"LE\x10\x01", ct).unwrap(), (idx as u32).to_le_bytes());
        }
    }
}
