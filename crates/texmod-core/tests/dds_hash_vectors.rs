//! Diagnose the DDS dumps: show computed hashes, non-zero byte counts, and the
//! first bytes, to understand what original TexMod hashed.
//!   cargo test -p texmod-core --test dds_hash_vectors -- --nocapture

use std::path::{Path, PathBuf};

use texmod_core::hash::{parse_hash, quick_checksum};
use texmod_core::texture::parse_header;

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/binaries/TexMod Loader/TexMod/Out")
}

#[test]
fn diagnose() {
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
        let Ok(info) = parse_header(&b) else {
            continue;
        };
        let surface = &b[info.data_offset.min(b.len())..];
        let nonzero = surface.iter().filter(|&&c| c != 0).count();
        let head: Vec<String> = surface
            .iter()
            .take(16)
            .map(|c| format!("{c:02X}"))
            .collect();
        eprintln!(
            "{name}: want=0x{hash:08X} qc(surface)=0x{:08X} qc(file)=0x{:08X} crc32(surface)=0x{:08X} crc32(file)=0x{:08X} len={} nonzero={} head={}",
            quick_checksum(surface),
            quick_checksum(&b),
            crc32fast::hash(surface),
            crc32fast::hash(&b),
            surface.len(),
            nonzero,
            head.join(" ")
        );
    }
}
