//! DDS header parsing and (dependency-free) decode to RGBA8.
//!
//! Supports the block formats TexMod-era games use (BC1/DXT1, BC2/DXT3,
//! BC3/DXT5, BC4, BC5/ATI2) plus uncompressed 32-bit formats, decoding the
//! first mip level. This is enough for validation, previews, and feeding a
//! backend that needs CPU-side pixels.

use crate::error::{Error, Result};

pub const DDS_MAGIC: u32 = 0x2053_4444; // "DDS "

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdsFormat {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    /// Uncompressed 32-bit; channel order comes from the header masks.
    Rgb32,
    Unknown([u8; 4]),
}

impl DdsFormat {
    pub fn name(&self) -> String {
        match self {
            DdsFormat::Bc1 => "BC1/DXT1".into(),
            DdsFormat::Bc2 => "BC2/DXT3".into(),
            DdsFormat::Bc3 => "BC3/DXT5".into(),
            DdsFormat::Bc4 => "BC4/ATI1".into(),
            DdsFormat::Bc5 => "BC5/ATI2".into(),
            DdsFormat::Rgb32 => "32-bit uncompressed".into(),
            DdsFormat::Unknown(fc) => format!("FourCC {:?}", String::from_utf8_lossy(fc)),
        }
    }

    /// FourCC tag for block-compressed formats (`[0;4]` otherwise).
    pub fn fourcc(&self) -> [u8; 4] {
        match self {
            DdsFormat::Bc1 => *b"DXT1",
            DdsFormat::Bc2 => *b"DXT3",
            DdsFormat::Bc3 => *b"DXT5",
            DdsFormat::Bc4 => *b"ATI1",
            DdsFormat::Bc5 => *b"ATI2",
            _ => [0, 0, 0, 0],
        }
    }

    /// Bits per pixel TexMod uses to size the hashed surface for this format.
    ///
    /// Mirrors `GetBitsFromFormat` from the uMod source, which lists no
    /// ATI1/ATI2 case and defaults unlisted compressed formats to 4 bpp.
    pub fn bits_per_pixel(&self) -> u32 {
        match self {
            DdsFormat::Bc1 => 4,
            DdsFormat::Bc2 | DdsFormat::Bc3 => 8,
            DdsFormat::Bc4 | DdsFormat::Bc5 => 4,
            DdsFormat::Rgb32 => 32,
            DdsFormat::Unknown(_) => 4,
        }
    }
}

const fn four_cc(tag: [u8; 4]) -> u32 {
    tag[0] as u32 | (tag[1] as u32) << 8 | (tag[2] as u32) << 16 | (tag[3] as u32) << 24
}

/// Bits per pixel TexMod's format table assigns to a `D3DFORMAT` value.
///
/// This reproduces `GetBitsFromFormat` from the uMod source (which credits RS,
/// the author of TexMod), including its `default: 4` for unlisted and
/// compressed formats. TexMod sizes the hash input as
/// `bits * width * height / 8`; see [`crate::hash::texmod_hash_len`].
pub fn d3dformat_bits_per_pixel(format: u32) -> u32 {
    match format {
        118 => 1, // D3DFMT_A1
        // 8-bit (includes D3DFMT_FORCE_DWORD, as in the reference table)
        27 | 28 | 40 | 41 | 50 | 52 | 85 | 0x7fff_ffff => 8,
        // 16-bit
        23 | 24 | 25 | 26 | 29 | 30 | 51 | 60 | 61 | 70 | 73 | 80 | 81 | 101 | 111 | 117 => 16,
        // 24-bit
        20 => 24,
        // 32-bit
        21 | 22 | 31 | 32 | 33 | 34 | 35 | 62 | 63 | 64 | 67 | 71 | 75 | 77 | 79 | 82 | 83 | 84
        | 102 | 112 | 114 => 32,
        // 64-bit
        36 | 110 | 113 | 115 => 64,
        // 128-bit
        116 => 128,
        f if f == four_cc(*b"UYVY")
            || f == four_cc(*b"YUY2")
            || f == four_cc(*b"RGBG")
            || f == four_cc(*b"GRGB") =>
        {
            16
        }
        f if f == four_cc(*b"DXT2")
            || f == four_cc(*b"DXT3")
            || f == four_cc(*b"DXT4")
            || f == four_cc(*b"DXT5") =>
        {
            8
        }
        // DXT1, ATI1/ATI2, and every unlisted/compressed format.
        _ => 4,
    }
}

/// Wrap raw surface bytes (first mip only) in a DDS container.
pub fn wrap_dds(
    width: u32,
    height: u32,
    format: DdsFormat,
    mip_count: u32,
    data: &[u8],
) -> Vec<u8> {
    let compressed = matches!(
        format,
        DdsFormat::Bc1 | DdsFormat::Bc2 | DdsFormat::Bc3 | DdsFormat::Bc4 | DdsFormat::Bc5
    );
    let mut h = vec![0u8; 128];
    h[0..4].copy_from_slice(b"DDS ");
    h[4..8].copy_from_slice(&124u32.to_le_bytes());

    let mut flags: u32 = 0x1 | 0x2 | 0x4 | 0x1000; // CAPS|HEIGHT|WIDTH|PIXELFORMAT
    if mip_count > 1 {
        flags |= 0x20000; // MIPMAPCOUNT
    }
    if compressed {
        flags |= 0x80000; // LINEARSIZE
    } else {
        flags |= 0x8; // PITCH
    }
    h[8..12].copy_from_slice(&flags.to_le_bytes());
    h[12..16].copy_from_slice(&height.to_le_bytes());
    h[16..20].copy_from_slice(&width.to_le_bytes());
    let linear = if compressed {
        let bs: u32 = match format {
            DdsFormat::Bc1 | DdsFormat::Bc4 => 8,
            _ => 16,
        };
        width.div_ceil(4) * height.div_ceil(4) * bs
    } else {
        width * 4
    };
    h[20..24].copy_from_slice(&linear.to_le_bytes());
    h[28..32].copy_from_slice(&mip_count.max(1).to_le_bytes());

    h[76..80].copy_from_slice(&32u32.to_le_bytes());
    if compressed {
        h[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
        h[84..88].copy_from_slice(&format.fourcc());
    } else {
        h[80..84].copy_from_slice(&(0x40u32 | 0x1u32).to_le_bytes()); // RGB|ALPHAPIXELS
        h[88..92].copy_from_slice(&32u32.to_le_bytes());
        h[92..96].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        h[96..100].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        h[100..104].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        h[104..108].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A
    }
    h[108..112].copy_from_slice(&0x1000u32.to_le_bytes()); // DDSCAPS_TEXTURE
    h.extend_from_slice(data);
    h
}

#[derive(Debug, Clone, Copy)]
pub struct DdsInfo {
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    pub format: DdsFormat,
    /// Byte offset where surface data begins (128, or 148 for a DX10 header).
    pub data_offset: usize,
    pub r_mask: u32,
    pub g_mask: u32,
    pub b_mask: u32,
    pub a_mask: u32,
}

#[inline]
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn parse_header(b: &[u8]) -> Result<DdsInfo> {
    if b.len() < 128 {
        return Err(Error::Unsupported("DDS: file too short".into()));
    }
    if u32_at(b, 0) != DDS_MAGIC {
        return Err(Error::Unsupported("DDS: bad magic".into()));
    }
    let height = u32_at(b, 12);
    let width = u32_at(b, 16);
    let mip = match u32_at(b, 28) {
        0 => 1,
        m => m,
    };
    let four_cc = [b[84], b[85], b[86], b[87]];
    let bit_count = u32_at(b, 88);
    let r_mask = u32_at(b, 92);
    let g_mask = u32_at(b, 96);
    let b_mask = u32_at(b, 100);
    let a_mask = u32_at(b, 104);

    let (format, data_offset) = match &four_cc {
        b"DXT1" => (DdsFormat::Bc1, 128),
        b"DXT2" | b"DXT3" => (DdsFormat::Bc2, 128),
        b"DXT4" | b"DXT5" => (DdsFormat::Bc3, 128),
        b"ATI1" | b"BC4U" | b"BC4S" => (DdsFormat::Bc4, 128),
        b"ATI2" | b"BC5U" | b"BC5S" => (DdsFormat::Bc5, 128),
        b"DX10" => (DdsFormat::Unknown(four_cc), 148),
        _ if bit_count == 32 => (DdsFormat::Rgb32, 128),
        _ => (DdsFormat::Unknown(four_cc), 128),
    };

    Ok(DdsInfo {
        width,
        height,
        mip_count: mip,
        format,
        data_offset,
        r_mask,
        g_mask,
        b_mask,
        a_mask,
    })
}

fn expand565(c: u16) -> [u8; 3] {
    let r = ((c >> 11) & 0x1F) as u32;
    let g = ((c >> 5) & 0x3F) as u32;
    let b = (c & 0x1F) as u32;
    [
        ((r * 255 + 15) / 31) as u8,
        ((g * 255 + 31) / 63) as u8,
        ((b * 255 + 15) / 31) as u8,
    ]
}

fn lerp3(a: [u8; 3], b: [u8; 3], wa: u32, wb: u32, div: u32) -> [u8; 3] {
    [
        ((a[0] as u32 * wa + b[0] as u32 * wb) / div) as u8,
        ((a[1] as u32 * wa + b[1] as u32 * wb) / div) as u8,
        ((a[2] as u32 * wa + b[2] as u32 * wb) / div) as u8,
    ]
}

/// Decode a BC1-style colour block (8 bytes) into 16 RGBA pixels.
fn bc1_block(blk: &[u8]) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let e0 = expand565(c0);
    let e1 = expand565(c1);

    let mut col = [[0u8; 4]; 4];
    col[0] = [e0[0], e0[1], e0[2], 255];
    col[1] = [e1[0], e1[1], e1[2], 255];
    if c0 > c1 {
        let c2 = lerp3(e0, e1, 2, 1, 3);
        let c3 = lerp3(e0, e1, 1, 2, 3);
        col[2] = [c2[0], c2[1], c2[2], 255];
        col[3] = [c3[0], c3[1], c3[2], 255];
    } else {
        let c2 = lerp3(e0, e1, 1, 1, 2);
        col[2] = [c2[0], c2[1], c2[2], 255];
        col[3] = [0, 0, 0, 0];
    }

    let mut idx: u32 = 0;
    for k in 0..4 {
        idx |= (blk[4 + k] as u32) << (8 * k);
    }
    let mut px = [[0u8; 4]; 16];
    for (i, p) in px.iter_mut().enumerate() {
        *p = col[((idx >> (i * 2)) & 3) as usize];
    }
    px
}

/// The 8 interpolated values of a BC4 alpha block.
fn bc4_values(blk: &[u8]) -> [u8; 8] {
    let a0 = blk[0] as u32;
    let a1 = blk[1] as u32;
    let mut a = [0u8; 8];
    a[0] = a0 as u8;
    a[1] = a1 as u8;
    if a0 > a1 {
        for i in 1..=6u32 {
            a[i as usize + 1] = (((7 - i) * a0 + i * a1) / 7) as u8;
        }
    } else {
        for i in 1..=4u32 {
            a[i as usize + 1] = (((5 - i) * a0 + i * a1) / 5) as u8;
        }
        a[6] = 0;
        a[7] = 255;
    }
    a
}

fn bc4_indices(blk: &[u8]) -> [u8; 16] {
    let vals = bc4_values(blk);
    let mut bits: u64 = 0;
    for k in 0..6 {
        bits |= (blk[2 + k] as u64) << (8 * k);
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = vals[((bits >> (i * 3)) & 7) as usize];
    }
    out
}

fn decode_block(format: DdsFormat, blk: &[u8]) -> [[u8; 4]; 16] {
    match format {
        DdsFormat::Bc1 => bc1_block(blk),
        DdsFormat::Bc2 => {
            let mut px = bc1_block(&blk[8..16]);
            for (i, p) in px.iter_mut().enumerate() {
                let nib = (blk[i / 2] >> ((i % 2) * 4)) & 0x0F;
                p[3] = nib * 17;
            }
            px
        }
        DdsFormat::Bc3 => {
            let mut px = bc1_block(&blk[8..16]);
            let alpha = bc4_indices(&blk[0..8]);
            for (i, p) in px.iter_mut().enumerate() {
                p[3] = alpha[i];
            }
            px
        }
        DdsFormat::Bc4 => {
            let ch = bc4_indices(&blk[0..8]);
            let mut px = [[0u8; 4]; 16];
            for (i, p) in px.iter_mut().enumerate() {
                *p = [ch[i], ch[i], ch[i], 255];
            }
            px
        }
        DdsFormat::Bc5 => {
            let r = bc4_indices(&blk[0..8]);
            let g = bc4_indices(&blk[8..16]);
            let mut px = [[0u8; 4]; 16];
            for (i, p) in px.iter_mut().enumerate() {
                *p = [r[i], g[i], 0, 255];
            }
            px
        }
        _ => [[0u8; 4]; 16],
    }
}

fn ch(v: u32, mask: u32, missing: u8) -> u8 {
    if mask == 0 {
        return missing;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    (((v & mask) >> shift) * 255 / max) as u8
}

/// Decode the first mip level to tightly packed RGBA8.
pub fn decode_rgba8(bytes: &[u8], info: &DdsInfo) -> Result<Vec<u8>> {
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 {
        return Err(Error::Unsupported("DDS: zero dimension".into()));
    }
    let mut out = vec![0u8; w * h * 4];

    match info.format {
        DdsFormat::Bc1 | DdsFormat::Bc2 | DdsFormat::Bc3 | DdsFormat::Bc4 | DdsFormat::Bc5 => {
            let bsize = match info.format {
                DdsFormat::Bc1 | DdsFormat::Bc4 => 8,
                _ => 16,
            };
            let bw = w.div_ceil(4);
            let bh = h.div_ceil(4);
            let need = info.data_offset + bw * bh * bsize;
            if bytes.len() < need {
                return Err(Error::Unsupported("DDS: truncated surface data".into()));
            }
            for by in 0..bh {
                for bx in 0..bw {
                    let off = info.data_offset + (by * bw + bx) * bsize;
                    let px = decode_block(info.format, &bytes[off..off + bsize]);
                    for y in 0..4 {
                        for x in 0..4 {
                            let (ix, iy) = (bx * 4 + x, by * 4 + y);
                            if ix >= w || iy >= h {
                                continue;
                            }
                            let src = px[y * 4 + x];
                            let di = (iy * w + ix) * 4;
                            out[di..di + 4].copy_from_slice(&src);
                        }
                    }
                }
            }
        }
        DdsFormat::Rgb32 => {
            let need = info.data_offset + w * h * 4;
            if bytes.len() < need {
                return Err(Error::Unsupported("DDS: truncated surface data".into()));
            }
            for i in 0..w * h {
                let v = u32_at(bytes, info.data_offset + i * 4);
                out[i * 4] = ch(v, info.r_mask, 0);
                out[i * 4 + 1] = ch(v, info.g_mask, 0);
                out[i * 4 + 2] = ch(v, info.b_mask, 0);
                out[i * 4 + 3] = ch(v, info.a_mask, 255);
            }
        }
        DdsFormat::Unknown(fc) => {
            return Err(Error::Unsupported(format!(
                "DDS: unsupported FourCC {:?}",
                String::from_utf8_lossy(&fc)
            )));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_dds() {
        assert!(parse_header(&[0u8; 128]).is_err());
        assert!(parse_header(b"DDS ").is_err());
    }

    /// Build a minimal DXT1 DDS holding one solid-colour 4x4 block.
    fn solid_dxt1_dds(r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut hdr = vec![0u8; 128];
        hdr[0..4].copy_from_slice(b"DDS ");
        hdr[4..8].copy_from_slice(&124u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&4u32.to_le_bytes()); // height
        hdr[16..20].copy_from_slice(&4u32.to_le_bytes()); // width
        hdr[76..80].copy_from_slice(&32u32.to_le_bytes()); // pf size
        hdr[84..88].copy_from_slice(b"DXT1");
        // Two identical 565 colours so c0 > c1 is false; index 0 -> colour 0.
        let c: u16 = (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3);
        hdr.extend_from_slice(&c.to_le_bytes());
        hdr.extend_from_slice(&c.to_le_bytes());
        hdr.extend_from_slice(&[0u8; 4]); // all indices 0
        hdr
    }

    #[test]
    fn decodes_solid_dxt1_block() {
        let dds = solid_dxt1_dds(255, 0, 0);
        let info = parse_header(&dds).unwrap();
        assert_eq!(info.format, DdsFormat::Bc1);
        assert_eq!((info.width, info.height), (4, 4));
        let px = decode_rgba8(&dds, &info).unwrap();
        assert_eq!(px.len(), 4 * 4 * 4);
        // First pixel should be strongly red.
        assert!(px[0] > 200 && px[1] < 40 && px[2] < 40);
    }

    #[test]
    fn wraps_and_reparses() {
        // One solid-red DXT1 block wrapped, then parsed back and decoded.
        let c: u16 = 31 << 11;
        let mut data = Vec::new();
        data.extend_from_slice(&c.to_le_bytes());
        data.extend_from_slice(&c.to_le_bytes());
        data.extend_from_slice(&[0u8; 4]);
        let dds = wrap_dds(4, 4, DdsFormat::Bc1, 1, &data);
        let info = parse_header(&dds).unwrap();
        assert_eq!(info.format, DdsFormat::Bc1);
        assert_eq!((info.width, info.height), (4, 4));
        let px = decode_rgba8(&dds, &info).unwrap();
        assert!(px[0] > 200 && px[1] < 40);
    }

    #[test]
    fn wraps_uncompressed() {
        let data = vec![0u8; 4 * 4 * 4];
        let dds = wrap_dds(4, 4, DdsFormat::Rgb32, 1, &data);
        let info = parse_header(&dds).unwrap();
        assert_eq!(info.format, DdsFormat::Rgb32);
        let px = decode_rgba8(&dds, &info).unwrap();
        assert_eq!(px.len(), 4 * 4 * 4);
    }

    #[test]
    fn decodes_solid_bc4() {
        let mut hdr = vec![0u8; 128];
        hdr[0..4].copy_from_slice(b"DDS ");
        hdr[4..8].copy_from_slice(&124u32.to_le_bytes());
        hdr[12..16].copy_from_slice(&4u32.to_le_bytes());
        hdr[16..20].copy_from_slice(&4u32.to_le_bytes());
        hdr[76..80].copy_from_slice(&32u32.to_le_bytes());
        hdr[84..88].copy_from_slice(b"ATI1");
        hdr.push(200);
        hdr.push(10); // a0 > a1
        hdr.extend_from_slice(&[0u8; 6]);
        let info = parse_header(&hdr).unwrap();
        let px = decode_rgba8(&hdr, &info).unwrap();
        assert_eq!(px[0], 200);
        assert_eq!(px[3], 255);
    }
}
