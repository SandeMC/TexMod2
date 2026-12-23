//! Minimal ZIP container reader/writer with legacy ZipCrypto support.
//!
//! Only what TPF needs: STORE and DEFLATE methods, optional ZipCrypto
//! encryption, and byte-exact control over headers so packages round-trip
//! through the original TexMod.
//!
//! The central directory can be listed without inflating entry data, which
//! keeps validation of large packs cheap.

use crate::error::{Error, Result};
use crate::zipcrypto::{encryption_header, ZipCrypto};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use std::io::{Read, Write};

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;

const FLAG_ENCRYPTED: u16 = 0x0001;

pub const METHOD_STORE: u16 = 0;
pub const METHOD_DEFLATE: u16 = 8;

#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

impl ZipEntry {
    pub fn new(name: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            data: data.into(),
        }
    }
}

/// Central-directory metadata for one entry (no data inflated).
#[derive(Debug, Clone)]
pub struct ZipMeta {
    pub name: String,
    pub flags: u16,
    pub method: u16,
    pub crc: u32,
    pub comp_size: usize,
    pub uncomp_size: usize,
    pub local_header_offset: usize,
}

impl ZipMeta {
    pub fn is_encrypted(&self) -> bool {
        self.flags & FLAG_ENCRYPTED != 0
    }
}

#[inline]
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Find the End Of Central Directory record, tolerating a trailing archive
/// comment. Returns the EOCD offset.
fn find_eocd(buf: &[u8]) -> Option<usize> {
    if buf.len() < 22 {
        return None;
    }
    let start = buf.len().saturating_sub(22 + 0xffff);
    let mut i = buf.len() - 22;
    loop {
        if u32_at(buf, i) == SIG_EOCD {
            return Some(i);
        }
        if i == start {
            return None;
        }
        i -= 1;
    }
}

/// List central-directory entries without inflating any data.
pub fn list(buf: &[u8]) -> Result<Vec<ZipMeta>> {
    let eocd = find_eocd(buf).ok_or_else(|| Error::Zip("EOCD not found".into()))?;
    let total = u16_at(buf, eocd + 10) as usize;
    let cd_offset = u32_at(buf, eocd + 16) as usize;
    if cd_offset > buf.len() {
        return Err(Error::Zip("central directory offset out of range".into()));
    }

    let mut out = Vec::with_capacity(total);
    let mut p = cd_offset;
    for _ in 0..total {
        if p + 46 > buf.len() || u32_at(buf, p) != SIG_CENTRAL {
            return Err(Error::Zip("bad central directory header".into()));
        }
        let flags = u16_at(buf, p + 8);
        let method = u16_at(buf, p + 10);
        let crc = u32_at(buf, p + 16);
        let comp_size = u32_at(buf, p + 20) as usize;
        let uncomp_size = u32_at(buf, p + 24) as usize;
        let nlen = u16_at(buf, p + 28) as usize;
        let elen = u16_at(buf, p + 30) as usize;
        let clen = u16_at(buf, p + 32) as usize;
        let lho = u32_at(buf, p + 42) as usize;
        if p + 46 + nlen > buf.len() {
            return Err(Error::Zip("central directory name out of range".into()));
        }
        let name = String::from_utf8_lossy(&buf[p + 46..p + 46 + nlen]).into_owned();
        p += 46 + nlen + elen + clen;

        if name.ends_with('/') {
            continue; // directory entry
        }
        out.push(ZipMeta {
            name,
            flags,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_header_offset: lho,
        });
    }
    Ok(out)
}

/// The archive's EOCD comment, if any (used by ordinary ZIP mods).
pub fn read_comment(buf: &[u8]) -> Option<String> {
    let eocd = find_eocd(buf)?;
    if eocd + 22 > buf.len() {
        return None;
    }
    let clen = u16_at(buf, eocd + 20) as usize;
    let start = eocd + 22;
    let end = start.checked_add(clen)?.min(buf.len());
    if end <= start {
        return None;
    }
    let text = String::from_utf8_lossy(&buf[start..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Inflate and return a single entry's data.
pub fn read_meta(buf: &[u8], m: &ZipMeta, password: Option<&[u8]>) -> Result<ZipEntry> {
    let lho = m.local_header_offset;
    if lho + 30 > buf.len() || u32_at(buf, lho) != SIG_LOCAL {
        return Err(Error::Zip(format!("bad local header for '{}'", m.name)));
    }
    let lnlen = u16_at(buf, lho + 26) as usize;
    let lelen = u16_at(buf, lho + 28) as usize;
    let data_start = lho + 30 + lnlen + lelen;
    if data_start + m.comp_size > buf.len() {
        return Err(Error::Zip(format!("data out of range for '{}'", m.name)));
    }
    let mut raw = buf[data_start..data_start + m.comp_size].to_vec();

    if m.is_encrypted() {
        let pw = password.ok_or_else(|| {
            Error::ZipCrypto(format!(
                "entry '{}' is encrypted but no password supplied",
                m.name
            ))
        })?;
        if raw.len() < 12 {
            return Err(Error::ZipCrypto(format!(
                "short encryption header for '{}'",
                m.name
            )));
        }
        let mut cipher = ZipCrypto::new_password(pw);
        cipher.decrypt(&mut raw);
        // The ZipCrypto 12-byte header's final byte is a check value whose
        // convention varies between writers (CRC high byte, uncompressed-size
        // high byte, or DOS-time high byte for streamed entries). The CRC check
        // after decompression below is authoritative, so do not hard-fail here.
        raw.drain(0..12);
    }

    let data = match m.method {
        METHOD_STORE => raw,
        METHOD_DEFLATE => {
            let mut d = DeflateDecoder::new(&raw[..]);
            let mut v = Vec::with_capacity(m.uncomp_size);
            d.read_to_end(&mut v)?;
            v
        }
        other => return Err(Error::Unsupported(format!("zip method {other}"))),
    };

    if m.crc != 0 && crc32fast::hash(&data) != m.crc {
        return Err(Error::Zip(format!("CRC mismatch for '{}'", m.name)));
    }
    if m.uncomp_size != 0 && data.len() != m.uncomp_size {
        return Err(Error::Zip(format!("size mismatch for '{}'", m.name)));
    }
    Ok(ZipEntry {
        name: m.name.clone(),
        data,
    })
}

/// Read every entry's data.
pub fn read(buf: &[u8], password: Option<&[u8]>) -> Result<Vec<ZipEntry>> {
    list(buf)?
        .iter()
        .map(|m| read_meta(buf, m, password))
        .collect()
}

/// Read a single entry by exact name (first match).
pub fn read_named(buf: &[u8], name: &str, password: Option<&[u8]>) -> Result<Option<ZipEntry>> {
    match list(buf)?.iter().find(|m| m.name == name) {
        Some(m) => Ok(Some(read_meta(buf, m, password)?)),
        None => Ok(None),
    }
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
    e.write_all(data)?;
    Ok(e.finish()?)
}

/// Write a ZIP archive. When `password` is `Some`, every entry is ZipCrypto
/// encrypted. `compress` selects DEFLATE vs. STORE.
pub fn write(entries: &[ZipEntry], password: Option<&[u8]>, compress: bool) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let dos_time: u16 = 0;
    let dos_date: u16 = 0x5C21; // 2026-01-01

    for (i, e) in entries.iter().enumerate() {
        let crc = crc32fast::hash(&e.data);
        let (method, mut body) = if compress {
            (METHOD_DEFLATE, deflate(&e.data)?)
        } else {
            (METHOD_STORE, e.data.clone())
        };

        let mut flags: u16 = 0;
        let mut csize = body.len() as u32;
        if let Some(pw) = password {
            flags |= FLAG_ENCRYPTED;
            let mut cipher = ZipCrypto::new_password(pw);
            let mut header =
                encryption_header(crc, (i as u8).wrapping_mul(0x9E).wrapping_add(0x37));
            cipher.encrypt(&mut header);
            cipher.encrypt(&mut body);
            let mut enc = Vec::with_capacity(12 + body.len());
            enc.extend_from_slice(&header);
            enc.extend_from_slice(&body);
            body = enc;
            csize = body.len() as u32;
        }

        let usize_ = e.data.len() as u32;
        let name = e.name.as_bytes();
        let offset = out.len() as u32;

        out.extend_from_slice(&SIG_LOCAL.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&csize.to_le_bytes());
        out.extend_from_slice(&usize_.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&body);

        central.extend_from_slice(&SIG_CENTRAL.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&dos_time.to_le_bytes());
        central.extend_from_slice(&dos_date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&csize.to_le_bytes());
        central.extend_from_slice(&usize_.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    let count = entries.len() as u16;
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_plain() {
        let entries = vec![
            ZipEntry::new("a.txt", b"hello world".to_vec()),
            ZipEntry::new("dir/b.bin", (0u8..=255).collect::<Vec<u8>>()),
        ];
        let z = write(&entries, None, true).unwrap();
        let back = read(&z, None).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, "a.txt");
        assert_eq!(back[0].data, b"hello world");
        assert_eq!(back[1].data.len(), 256);
        assert_eq!(list(&z).unwrap().len(), 2);
    }

    #[test]
    fn round_trip_encrypted() {
        let pw = b"\x73\x2A\x63\x7D\x5F\x0A\xA6\xBD";
        let entries = vec![
            ZipEntry::new("texmod.def", b"0x12345678|t.dds\n".to_vec()),
            ZipEntry::new("t.dds", vec![7u8; 4096]),
        ];
        let z = write(&entries, Some(pw), true).unwrap();
        let back = read(&z, Some(pw)).unwrap();
        assert_eq!(back[0].data, b"0x12345678|t.dds\n");
        assert_eq!(back[1].data, vec![7u8; 4096]);
        let one = read_named(&z, "t.dds", Some(pw)).unwrap().unwrap();
        assert_eq!(one.data, vec![7u8; 4096]);
    }

    #[test]
    fn wrong_password_fails() {
        let entries = vec![ZipEntry::new("x", vec![1, 2, 3, 4, 5])];
        let z = write(&entries, Some(b"right"), true).unwrap();
        assert!(read(&z, Some(b"wrong")).is_err());
    }
}
