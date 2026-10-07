//! One-off brute force against original TexMod logging dumps: try every 32-bit
//! channel permutation and row order to see if any reproduces the `0xHASH`.
//!   cargo test -p texmod-core --test texmod_out_analysis -- --nocapture

use std::path::{Path, PathBuf};

use texmod_core::hash::{parse_hash, quick_checksum};

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/binaries/TexMod Loader/TexMod/Out")
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn flips(px: &[u8], row: usize, h: usize, bpp: usize) -> Vec<u8> {
    let stride = row * bpp;
    let mut out = Vec::with_capacity(stride * h);
    for y in (0..h).rev() {
        out.extend_from_slice(&px[y * stride..(y + 1) * stride]);
    }
    out
}

fn permutations() -> Vec<[usize; 4]> {
    let mut out = Vec::new();
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    if a != b && a != c && a != d && b != c && b != d && c != d {
                        out.push([a, b, c, d]);
                    }
                }
            }
        }
    }
    out
}

#[test]
fn analyze() {
    let dir = out_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("TexMod/Out not present; skipping");
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("bmp")) == Some(true))
        .collect();
    files.sort();
    files.truncate(6);

    let perms = permutations();
    let mut wins = 0;
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(hash) = name
            .rsplit('_')
            .next()
            .and_then(|s| s.strip_suffix(".bmp"))
            .and_then(parse_hash)
        else {
            continue;
        };
        let b = std::fs::read(path).unwrap();
        if b.len() < 54 || &b[0..2] != b"BM" {
            continue;
        }
        let bytes_pp = u16_at(&b, 28) as usize / 8;
        if bytes_pp == 0 {
            continue;
        }
        let w = i32_at(&b, 18).unsigned_abs() as usize;
        let h = i32_at(&b, 22).unsigned_abs() as usize;
        let offset = u32_at(&b, 10) as usize;
        let tight_len = w * h * bytes_pp;
        if b.len() < offset + tight_len {
            continue;
        }
        let tight = &b[offset..offset + tight_len];

        let mut found: Option<String> = None;
        if bytes_pp == 4 {
            for (order, alpha_fill) in perms
                .iter()
                .flat_map(|p| [(*p, None), (*p, Some(0x00u8)), (*p, Some(0xFFu8))])
            {
                let mut buf = vec![0u8; tight.len()];
                for (i, px) in tight.chunks_exact(4).enumerate() {
                    let mut o = [px[order[0]], px[order[1]], px[order[2]], px[order[3]]];
                    if let Some(a) = alpha_fill {
                        o[3] = a;
                    }
                    buf[i * 4..i * 4 + 4].copy_from_slice(&o);
                }
                if quick_checksum(&buf) == hash {
                    found = Some(format!("order={order:?} alpha={alpha_fill:?} bottomup"));
                    break;
                }
                let flipped = flips(&buf, w, h, 4);
                if quick_checksum(&flipped) == hash {
                    found = Some(format!("order={order:?} alpha={alpha_fill:?} topdown"));
                    break;
                }
            }
        }
        if let Some(f) = found {
            wins += 1;
            eprintln!("{name}: MATCH via {f}");
        }
    }
    eprintln!("matches: {wins}/{}", files.len());
}
