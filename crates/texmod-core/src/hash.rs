//! Texture hashing.
//!
//! Original TexMod identifies a texture by a 32-bit hash of its surface data
//! (referred to by the community as a "CRC32", but actually a custom rolling
//! checksum). The exact byte length handed to the function and the byte source
//! (create-time data vs. locked surface) still need to be confirmed against the
//! binaries; `quick_checksum` implements the recovered algorithm verbatim and is
//! the single choke point to update once confirmed. See `docs/re/hash.md`.

/// The recovered TexMod checksum, applied over 32-bit little-endian words.
///
/// ```c
/// DWORD QuickChecksum(DWORD *pData, int size) {
///   if (!pData) return 0;
///   DWORD sum = *pData;
///   for (int i = 1; i < (size / 4); i++) {
///     DWORD tmp = pData[i];
///     tmp = (DWORD)(sum >> 29) + tmp;
///     tmp = (DWORD)(sum >> 17) + tmp;
///     sum = (DWORD)(sum << 3) ^ tmp;
///   }
///   return sum;
/// }
/// ```
///
/// `data.len()` is used as the `size` byte count. Callers that need a different
/// effective length (e.g. `width * height` of a smaller region) must pass a
/// slice of that length.
pub fn quick_checksum(data: &[u8]) -> u32 {
    let words = data.len() / 4;
    if words == 0 {
        return 0;
    }
    let mut sum = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    for i in 1..words {
        let o = i * 4;
        let mut tmp = u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        tmp = tmp.wrapping_add(sum >> 29);
        tmp = tmp.wrapping_add(sum >> 17);
        sum = (sum << 3) ^ tmp;
    }
    sum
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
    fn empty_is_zero() {
        assert_eq!(quick_checksum(&[]), 0);
        assert_eq!(quick_checksum(&[1, 2, 3]), 0); // < 1 word
    }

    #[test]
    fn single_word_is_itself() {
        assert_eq!(quick_checksum(&[0xEF, 0xBE, 0xAD, 0xDE]), 0xDEADBEEF);
    }

    #[test]
    fn is_deterministic_and_changes() {
        let a = [0u8; 64];
        let mut b = [0u8; 64];
        b[0] = 1;
        assert_eq!(quick_checksum(&a), quick_checksum(&a));
        assert_ne!(quick_checksum(&a), quick_checksum(&b));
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
