//! Texture hashing (TexMod-compatible).
//!
//! TexMod identifies a texture by a 32-bit checksum of its surface bytes. The
//! uMod author credits TexMod's author (RS) with the algorithm: a reflected
//! CRC-32 using polynomial `0xEDB88320`, initial value `0xFFFFFFFF`, and **no
//! final inversion** (standard zlib/IEEE CRC-32 finishes by XOR-ing the result
//! with `0xFFFFFFFF`). `texmod_checksum` therefore equals `!crc32fast::hash`.
//!
//! The number of bytes TexMod feeds the checksum is
//! `BitsPerPixel(format) * width * height / 8`, read from the start of the
//! level-0 `LockRect` buffer with the pitch ignored. This reproduces TexMod's
//! behavior exactly, including its failure to account for row padding; see
//! `docs/re/hash.md`. Callers must pass exactly that many bytes.

/// TexMod's texture checksum over `data`.
///
/// Reflected CRC-32 (`0xEDB88320`, init `0xFFFFFFFF`) without the final XOR, so
/// it is the bitwise complement of the standard (zlib/IEEE) CRC-32.
pub fn texmod_checksum(data: &[u8]) -> u32 {
    !crc32fast::hash(data)
}

/// Number of surface bytes TexMod hashes for a level-0 texture.
///
/// `bits_per_pixel` is the value from TexMod's format table (see
/// `texture::d3dformat_bits_per_pixel`); this mirrors `BitsPerPixel * W * H / 8`
/// from the uMod source, which does **not** account for pitch padding.
pub fn texmod_hash_len(bits_per_pixel: u32, width: u32, height: u32) -> usize {
    let bytes = bits_per_pixel as u64 * width as u64 * height as u64 / 8;
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Parse a hash as it appears in `.def`/`.log` lines or `*_0xHASH.ext` names.
///
/// Accepts an optional `0x`/`0X` prefix and is always interpreted as base 16,
/// matching uMod's `ToULong(..., 16)`.
pub fn parse_hash(text: &str) -> Option<u32> {
    let t = text.trim();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    if t.is_empty() {
        return None;
    }
    u32::from_str_radix(t, 16).ok()
}

/// Format a hash the way TexMod writes it in definition files: `0x` + 8 hex.
pub fn format_hash(hash: u32) -> String {
    format!("0x{hash:08X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_known_crc32_vectors() {
        // Standard IEEE CRC-32 of "123456789" is 0xCBF43926; TexMod omits the
        // final XOR, so its value is the complement.
        assert_eq!(texmod_checksum(b"123456789"), 0xCBF4_3926 ^ 0xFFFF_FFFF);
        // Empty input: CRC32 of nothing is 0, so TexMod's value is all ones.
        assert_eq!(texmod_checksum(&[]), 0xFFFF_FFFF);
    }

    #[test]
    fn all_zero_2048_matches_real_texmod_dump() {
        // SPEED2.EXE_0x0E174561.dds is a 256x2 32-bit all-zero texture; TexMod
        // named it with this hash. QuickChecksum gives 0 here and was wrong.
        assert_eq!(texmod_checksum(&[0u8; 2048]), 0x0E17_4561);
    }

    #[test]
    fn hash_len_uses_bits_per_pixel() {
        assert_eq!(texmod_hash_len(4, 256, 256), 32768); // DXT1
        assert_eq!(texmod_hash_len(8, 256, 256), 65536); // DXT3/DXT5
        assert_eq!(texmod_hash_len(32, 256, 2), 2048); // A8R8G8B8
    }

    #[test]
    fn is_deterministic_and_changes() {
        let a = [0u8; 64];
        let mut b = [0u8; 64];
        b[0] = 1;
        assert_eq!(texmod_checksum(&a), texmod_checksum(&a));
        assert_ne!(texmod_checksum(&a), texmod_checksum(&b));
    }

    #[test]
    fn hash_parsing() {
        assert_eq!(parse_hash("0x487289A3"), Some(0x4872_89A3));
        assert_eq!(parse_hash("487289a3"), Some(0x4872_89A3));
        assert_eq!(parse_hash("0x0"), Some(0));
        assert_eq!(parse_hash(""), None);
        assert_eq!(parse_hash("zz"), None);
        assert_eq!(format_hash(0x4872_89A3), "0x487289A3");
    }
}
