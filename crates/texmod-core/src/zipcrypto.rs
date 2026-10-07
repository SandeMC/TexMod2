//! Legacy PKZIP `ZipCrypto` stream cipher (a.k.a. "traditional PKWARE encryption").
//!
//! Implemented directly (rather than pulling in a zip crate) so TPF read/write
//! can guarantee byte-level control over the container, which strict parity
//! requires.

/// Single-byte CRC-32 update used by ZipCrypto's key schedule (poly 0xEDB88320).
#[inline]
fn crc32_byte(crc: u32, b: u8) -> u32 {
    let mut c = (crc ^ b as u32) & 0xff;
    for _ in 0..8 {
        c = if c & 1 != 0 {
            0xEDB8_8320 ^ (c >> 1)
        } else {
            c >> 1
        };
    }
    c ^ (crc >> 8)
}

#[derive(Debug, Clone)]
pub struct ZipCrypto {
    key0: u32,
    key1: u32,
    key2: u32,
}

impl Default for ZipCrypto {
    fn default() -> Self {
        Self::new()
    }
}

impl ZipCrypto {
    pub fn new() -> Self {
        Self {
            key0: 0x1234_5678,
            key1: 0x2345_6789,
            key2: 0x3456_7890,
        }
    }

    /// Initialize the cipher and mix in the password bytes.
    pub fn new_password(password: &[u8]) -> Self {
        let mut c = Self::new();
        for &b in password {
            c.update(b);
        }
        c
    }

    #[inline]
    fn update(&mut self, c: u8) {
        self.key0 = crc32_byte(self.key0, c);
        self.key1 = self.key1.wrapping_add(self.key0 & 0xff);
        self.key1 = self.key1.wrapping_mul(134_775_813).wrapping_add(1);
        self.key2 = crc32_byte(self.key2, (self.key1 >> 24) as u8);
    }

    #[inline]
    fn stream_byte(&self) -> u8 {
        let t = self.key2 | 2;
        ((t.wrapping_mul(t ^ 1)) >> 8) as u8
    }

    /// Encrypt `data` in place (plaintext -> ciphertext).
    pub fn encrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            let k = self.stream_byte();
            // Keys advance on the *plaintext* byte, then the byte is masked.
            self.update(*b);
            *b ^= k;
        }
    }

    /// Decrypt `data` in place (ciphertext -> plaintext).
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            let k = self.stream_byte();
            let p = *b ^ k;
            self.update(p);
            *b = p;
        }
    }
}

/// Build the 12-byte ZipCrypto encryption header: 11 check bytes + the high
/// byte of the entry CRC (the conventional check value for known-size entries).
pub fn encryption_header(crc: u32, fill: u8) -> [u8; 12] {
    let mut h = [fill; 12];
    h[11] = (crc >> 24) as u8;
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_round_trip() {
        let pw = b"secret-does-not-matter";
        let plain: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let mut buf = plain.clone();
        {
            let mut enc = ZipCrypto::new_password(pw);
            enc.encrypt(&mut buf);
        }
        assert_ne!(buf, plain);
        {
            let mut dec = ZipCrypto::new_password(pw);
            dec.decrypt(&mut buf);
        }
        assert_eq!(buf, plain);
    }
}
