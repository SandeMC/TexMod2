//! Try many candidate hash algorithms / byte ranges against the (DDS surface,
//! 0xHASH) pairs from original TexMod. If any variant matches several files,
//! that pins the algorithm.
//!   cargo test -p texmod-core --test hash_fit -- --nocapture

use std::path::{Path, PathBuf};

use texmod_core::hash::parse_hash;
use texmod_core::texture::{parse_header, DdsFormat};

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/binaries/TexMod Loader/TexMod/Out")
}

fn qc(words: &[u32]) -> u32 {
    if words.is_empty() {
        return 0;
    }
    let mut s = words[0];
    for &w in &words[1..] {
        let mut t = w;
        t = t.wrapping_add(s >> 29);
        t = t.wrapping_add(s >> 17);
        s = (s << 3) ^ t;
    }
    s
}

fn words(data: &[u8]) -> Vec<u32> {
    data.chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn variants(data: &[u8]) -> Vec<(&'static str, u32)> {
    let w = words(data);
    let mut out: Vec<(&'static str, u32)> = Vec::new();
    out.push(("qc", qc(&w)));
    out.push((
        "qc_seed0",
        w.iter().fold(0u32, |s, &x| {
            let mut t = x;
            t = t.wrapping_add(s >> 29);
            t = t.wrapping_add(s >> 17);
            (s << 3) ^ t
        }),
    ));
    out.push((
        "qc_mix",
        w.iter().fold(w.first().copied().unwrap_or(0), |s, &x| {
            let t = x.wrapping_add(s >> 29) ^ (s >> 17);
            (s << 3) ^ t
        }),
    ));
    out.push((
        "qc_add",
        w.iter().fold(w.first().copied().unwrap_or(0), |s, &x| {
            let mut t = x;
            t = t.wrapping_add(s >> 29);
            t = t.wrapping_add(s >> 17);
            (s << 3).wrapping_add(t)
        }),
    ));
    out.push((
        "qc_2715",
        w.iter().fold(w.first().copied().unwrap_or(0), |s, &x| {
            let mut t = x;
            t = t.wrapping_add(s >> 27);
            t = t.wrapping_add(s >> 15);
            (s << 5) ^ t
        }),
    ));
    out.push((
        "rotl3_xor",
        w.iter().fold(0u32, |s, &x| s.rotate_left(3) ^ x),
    ));
    out.push((
        "rotl3_xor_seed",
        w.iter().fold(w.first().copied().unwrap_or(0), |s, &x| {
            s.rotate_left(3) ^ x
        }),
    ));
    out.push((
        "rotl7_xor",
        w.iter().fold(0u32, |s, &x| s.rotate_left(7) ^ x),
    ));
    out.push((
        "djb2",
        w.iter().fold(5381u32, |s, &x| s.wrapping_mul(33) ^ x),
    ));
    out.push((
        "fnv1a_w",
        w.iter()
            .fold(2166136261u32, |s, &x| (s ^ x).wrapping_mul(16777619)),
    ));
    out.push((
        "fnv1a_b",
        data.iter()
            .fold(2166136261u32, |s, &b| (s ^ b as u32).wrapping_mul(16777619)),
    ));
    let mut h = 0u32;
    for &b in data {
        h = h.wrapping_add(b as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h = h.wrapping_add(h << 15);
    out.push(("jenkins", h));
    out
}

fn level0_len(fmt: DdsFormat, w: u32, h: u32) -> usize {
    let blocks = (w.div_ceil(4) as usize) * (h.div_ceil(4) as usize);
    match fmt {
        DdsFormat::Bc1 | DdsFormat::Bc4 => blocks * 8,
        DdsFormat::Bc2 | DdsFormat::Bc3 | DdsFormat::Bc5 => blocks * 16,
        DdsFormat::Rgb32 => w as usize * h as usize * 4,
        DdsFormat::Unknown(_) => 0,
    }
}

#[test]
fn fit() {
    let dir = out_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("TexMod/Out not present; skipping");
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("dds")) == Some(true))
        .collect();
    files.sort();

    // For each (algorithm, size mode), count matching files.
    let mut tally: std::collections::HashMap<(&'static str, &'static str), usize> =
        std::collections::HashMap::new();

    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(hash) = name
            .strip_suffix(".dds")
            .and_then(|s| s.rsplit('_').next())
            .and_then(parse_hash)
        else {
            continue;
        };
        let b = std::fs::read(path).unwrap();
        let Ok(info) = parse_header(&b) else { continue };
        let surface = &b[info.data_offset.min(b.len())..];
        let l0 = level0_len(info.format, info.width, info.height);
        let mut ranges: Vec<(&'static str, &[u8])> = vec![("full", surface)];
        if l0 > 0 && surface.len() >= l0 {
            ranges.push(("level0", &surface[..l0]));
        }
        for (rname, data) in ranges {
            for (aname, h) in variants(data) {
                if h == hash {
                    *tally.entry((aname, rname)).or_insert(0) += 1;
                }
            }
        }
    }

    let mut v: Vec<_> = tally.into_iter().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.1));
    for ((a, r), n) in v.iter().take(20) {
        eprintln!("{n:>3}  {a} / {r}");
    }
    eprintln!("files: {}", files.len());
}
