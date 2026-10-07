//! Brute-force the byte range for `quick_checksum` on the uncompressed DDS
//! dumps, where the DDS surface should equal the hashed bytes.
//!   cargo test -p texmod-core --test hash_brute -- --nocapture

use std::path::{Path, PathBuf};

use texmod_core::hash::{parse_hash, quick_checksum};
use texmod_core::texture::{parse_header, DdsFormat};

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/binaries/TexMod Loader/TexMod/Out")
}

#[test]
fn brute_range() {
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
        let Ok(info) = parse_header(&b) else { continue };
        if info.format != DdsFormat::Rgb32 {
            continue;
        }
        let s = &b[info.data_offset.min(b.len())..];
        let mut hit = None;
        // every prefix length (aligned to 4)
        let mut cut = 4;
        while cut <= s.len() {
            if quick_checksum(&s[..cut]) == hash {
                hit = Some(format!("prefix {cut}"));
                break;
            }
            cut += 4;
        }
        // every suffix start
        if hit.is_none() {
            let mut start = 0;
            while start < s.len() {
                if quick_checksum(&s[start..]) == hash {
                    hit = Some(format!("suffix from {start}"));
                    break;
                }
                start += 4;
            }
        }
        eprintln!(
            "{name}: len={} want=0x{hash:08X} -> {}",
            s.len(),
            hit.unwrap_or_else(|| "no range".into())
        );
    }
}
