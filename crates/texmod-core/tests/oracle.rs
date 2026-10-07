//! Oracle: compare hashes computed by our in-game proxy against the
//! `NFSU2.tpf` definition (TexMod's own hashes of the same originals).
//!   cargo test -p texmod-core --test oracle -- --nocapture

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use texmod_core::hash::parse_hash;
use texmod_core::tpf;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

#[test]
fn compare_proxy_hashes_to_tpf_def() {
    let game = fixtures().join("NFSU2-game/NFSU2");
    let tpf_path = game.join("NFSU2.tpf");
    let log_path = game.join("texmod2_hashes.txt");

    if !tpf_path.exists() || !log_path.exists() {
        eprintln!("oracle inputs missing; skipping");
        return;
    }

    // TexMod's hashes (def inside the package).
    let bytes = std::fs::read(&tpf_path).unwrap();
    let def_text = tpf::read_def_text(&bytes).unwrap().unwrap_or_default();
    let defs = texmod_core::def::parse(&def_text).unwrap();
    let def_hashes: HashSet<u32> = defs.iter().map(|d| d.hash).collect();

    // Our proxy's hashes.
    let log = std::fs::read_to_string(&log_path).unwrap();
    let mut ours = Vec::new();
    for line in log.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((h, _)) = line.split_once('|') {
            if let Some(v) = parse_hash(h) {
                ours.push(v);
            }
        }
    }
    let ours_set: HashSet<u32> = ours.iter().copied().collect();

    let inter: Vec<u32> = ours_set.intersection(&def_hashes).copied().collect();
    eprintln!(
        "tpf def hashes: {} | proxy hashes: {} | intersection: {}",
        def_hashes.len(),
        ours_set.len(),
        inter.len()
    );
    if !inter.is_empty() {
        let mut v = inter.clone();
        v.sort_unstable();
        for h in v.iter().take(20) {
            eprintln!("  MATCH 0x{h:08X}");
        }
    } else {
        // Show a few of each to eyeball overlap.
        let mut a: Vec<u32> = ours_set.iter().copied().collect();
        let mut b: Vec<u32> = def_hashes.iter().copied().collect();
        a.sort_unstable();
        b.sort_unstable();
        eprintln!("  ours[:8]  = {:08X?}", &a[..a.len().min(8)]);
        eprintln!("  def[:8]   = {:08X?}", &b[..b.len().min(8)]);
    }
}
