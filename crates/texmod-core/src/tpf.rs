//! TPF package container.
//!
//! Layout (recovered from uMod, see `docs/re/tpf-format.md`):
//!
//! 1. The whole file is obfuscated by XOR-ing every 32-bit little-endian word
//!    with `0x3FA43FA4`; trailing 1-3 bytes are XOR-ed with `0xA4` each.
//! 2. The de-obfuscated payload is a standard ZIP archive.
//! 3. Every ZIP entry is ZipCrypto-encrypted with the fixed 42-byte password
//!    [`TPF_PASSWORD`].
//! 4. `texmod.def` (optional) maps `0xHASH|entry/name.ext`; the remaining
//!    entries are the replacement textures.
//! 5. An optional author/comment string is stored after the ZIP.

use crate::def::{self, DefEntry};
use crate::error::{Error, Result};
use crate::zip::{self, ZipEntry, ZipMeta};
use std::path::Path;

/// XOR obfuscation key, applied as little-endian `u32` words.
pub const TPF_XOR_KEY: u32 = 0x3FA4_3FA4;

/// Fixed 42-byte ZipCrypto password embedded in TPF packages.
pub const TPF_PASSWORD: [u8; 42] = [
    0x73, 0x2A, 0x63, 0x7D, 0x5F, 0x0A, 0xA6, 0xBD, 0x7D, 0x65, 0x7E, 0x67, 0x61, 0x2A, 0x7F, 0x7F,
    0x74, 0x61, 0x67, 0x5B, 0x60, 0x70, 0x45, 0x74, 0x5C, 0x22, 0x74, 0x5D, 0x6E, 0x6A, 0x73, 0x41,
    0x77, 0x6E, 0x46, 0x47, 0x77, 0x49, 0x0C, 0x4B, 0x46, 0x6F,
];

/// XOR the TPF obfuscation (symmetric) over `buf` in place.
pub fn xor_in_place(buf: &mut [u8]) {
    let words = buf.len() / 4;
    for i in 0..words {
        let o = i * 4;
        let w = u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) ^ TPF_XOR_KEY;
        buf[o..o + 4].copy_from_slice(&w.to_le_bytes());
    }
    let tail = (TPF_XOR_KEY & 0xFF) as u8;
    for b in buf[words * 4..].iter_mut() {
        *b ^= tail;
    }
}

/// Return a de-obfuscated copy of a TPF byte buffer.
pub fn deobfuscate(bytes: &[u8]) -> Vec<u8> {
    let mut v = bytes.to_vec();
    xor_in_place(&mut v);
    v
}

/// Return an obfuscated copy of a plaintext payload.
pub fn obfuscate(bytes: &[u8]) -> Vec<u8> {
    let mut v = bytes.to_vec();
    xor_in_place(&mut v);
    v
}

/// Strip trailing NUL bytes (used by uMod after de-XOR to find the real length).
pub fn trim_trailing_zeros(buf: &mut Vec<u8>) {
    while matches!(buf.last(), Some(0)) {
        buf.pop();
    }
}

/// Read the ZIP entries from a TPF file's bytes.
pub fn read_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>> {
    let plain = deobfuscate(bytes);
    zip::read(&plain, Some(&TPF_PASSWORD))
}

/// List a TPF's archive entries without inflating any data (cheap for large
/// packs; use [`read_entry`] to pull individual entries).
pub fn list_entries(bytes: &[u8]) -> Result<Vec<ZipMeta>> {
    let plain = deobfuscate(bytes);
    zip::list(&plain)
}

/// Read a single named entry from a TPF (first match).
pub fn read_entry(bytes: &[u8], name: &str) -> Result<Option<ZipEntry>> {
    let plain = deobfuscate(bytes);
    zip::read_named(&plain, name, Some(&TPF_PASSWORD))
}

/// Read the embedded `texmod.def` text, if present.
pub fn read_def_text(bytes: &[u8]) -> Result<Option<String>> {
    Ok(read_entry(bytes, "texmod.def")?.map(|e| String::from_utf8_lossy(&e.data).into_owned()))
}

/// Read the author/comment string, if present, from a TPF file's bytes.
pub fn read_comment(bytes: &[u8]) -> Option<String> {
    let plain = deobfuscate(bytes);
    // The ZIP's own EOCD comment is authoritative when present.
    if let Some(eocd) = find_eocd(&plain) {
        let clen = u16::from_le_bytes([plain[eocd + 20], plain[eocd + 21]]) as usize;
        let end = eocd + 22 + clen;
        let after = &plain[end.min(plain.len())..];
        let trimmed = after.strip_suffix(&[0]).unwrap_or(after);
        if !trimmed.is_empty() {
            if let Ok(s) = std::str::from_utf8(trimmed) {
                let s = s.trim_matches('\0').trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn find_eocd(buf: &[u8]) -> Option<usize> {
    if buf.len() < 22 {
        return None;
    }
    let start = buf.len().saturating_sub(22 + 0xffff);
    let mut i = buf.len() - 22;
    loop {
        if u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) == 0x0605_4b50 {
            return Some(i);
        }
        if i == start {
            return None;
        }
        i -= 1;
    }
}

/// Build TPF bytes from ZIP entries (a `texmod.def` entry plus textures).
pub fn write_entries(entries: &[ZipEntry], comment: Option<&str>) -> Result<Vec<u8>> {
    let mut zip_bytes = zip::write(entries, Some(&TPF_PASSWORD), true)?;
    if let Some(c) = comment {
        if !c.is_empty() {
            zip_bytes.extend_from_slice(c.as_bytes());
            zip_bytes.push(0);
        }
    }
    Ok(obfuscate(&zip_bytes))
}

/// Normalize a def/zip path: forward slashes, no leading `./`/`/`/`\`.
pub fn normalize_entry_name(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest.to_string();
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest.to_string();
        } else {
            break;
        }
    }
    s
}

/// Build a TPF from a definition list, reading each texture relative to
/// `def_dir`. Entry names are the (normalized) def-relative paths.
pub fn build_from_def(def: &[DefEntry], def_dir: &Path, comment: Option<&str>) -> Result<Vec<u8>> {
    let mut entries: Vec<ZipEntry> = Vec::new();
    let mut def_text = String::new();
    for e in def {
        let src = e.resolve(def_dir);
        let data = std::fs::read(&src)
            .map_err(|err| Error::Tpf(format!("cannot read '{}': {err}", src.display())))?;
        let name = normalize_entry_name(&e.path);
        def_text.push_str(&crate::hash::format_hash(e.hash));
        def_text.push('|');
        def_text.push_str(&name);
        def_text.push('\n');
        if !entries.iter().any(|z| z.name == name) {
            entries.push(ZipEntry::new(name, data));
        }
    }
    entries.insert(0, ZipEntry::new("texmod.def", def_text.into_bytes()));
    write_entries(&entries, comment)
}

/// Extract the definition list from a set of TPF entries, if `texmod.def`
/// exists. Otherwise infer hashes from `*_0xHASH.ext` entry names.
pub fn def_from_entries(entries: &[ZipEntry]) -> Option<Result<Vec<DefEntry>>> {
    if let Some(d) = entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("texmod.def"))
    {
        let text = String::from_utf8_lossy(&d.data);
        return Some(def::parse(&text));
    }
    None
}

/// A TPF opened for repeated, cheap entry reads.
///
/// De-obfuscates once, so listing entries or pulling individual textures does
/// not re-XOR the whole archive each time (important for large packages).
pub struct TpfReader {
    plain: Vec<u8>,
}

impl TpfReader {
    pub fn open(bytes: &[u8]) -> Self {
        Self {
            plain: deobfuscate(bytes),
        }
    }

    /// Open directly from a file path.
    pub fn open_file(path: &Path) -> Result<Self> {
        Ok(Self::open(&std::fs::read(path)?))
    }

    /// List archive entries without inflating any data.
    pub fn entries(&self) -> Result<Vec<ZipMeta>> {
        zip::list(&self.plain)
    }

    /// Read one entry by name (inflates only that entry).
    pub fn read(&self, name: &str) -> Result<Option<ZipEntry>> {
        zip::read_named(&self.plain, name, Some(&TPF_PASSWORD))
    }

    /// The embedded `texmod.def` text, if present.
    pub fn def_text(&self) -> Result<Option<String>> {
        Ok(self
            .read("texmod.def")?
            .map(|e| String::from_utf8_lossy(&e.data).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_is_symmetric_and_word_aligned() {
        let original: Vec<u8> = (0u8..=255).cycle().take(137).collect();
        let mut buf = original.clone();
        xor_in_place(&mut buf);
        assert_ne!(buf, original);
        xor_in_place(&mut buf);
        assert_eq!(buf, original);
    }

    #[test]
    fn password_is_42_bytes() {
        assert_eq!(TPF_PASSWORD.len(), 42);
        assert_eq!(TPF_PASSWORD[0], 0x73);
        assert_eq!(TPF_PASSWORD[41], 0x6F);
    }

    #[test]
    fn build_and_read_round_trip() {
        let entries = vec![
            ZipEntry::new("texmod.def", b"0x00000001|a.dds\n".to_vec()),
            ZipEntry::new("a.dds", vec![9u8; 2048]),
        ];
        let tpf = write_entries(&entries, Some("unit test")).unwrap();
        let back = read_entries(&tpf).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].data, b"0x00000001|a.dds\n");
        assert_eq!(back[1].data, vec![9u8; 2048]);
        assert_eq!(read_comment(&tpf).as_deref(), Some("unit test"));
    }
}
