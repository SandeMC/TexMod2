//! Golden vectors: original TexMod's own DDS dumps are named with the hash it
//! computed (`SPEED2.EXE_0xHASH.dds`). Reproduce every hash from the saved
//! level-0 surface to prove the algorithm and the `bits * w * h / 8` size.
//!   cargo test -p texmod-core --test hash_vectors -- --nocapture
//!
//! Uses `reference/` (gitignored study material) and skips when it is absent.
//! Set `TEXMOD2_REQUIRE_GOLDEN=1` to turn a missing/empty vector set into a
//! failure instead of a skip.

use std::path::{Path, PathBuf};

use texmod_core::hash::{parse_hash, texmod_checksum, texmod_hash_len};
use texmod_core::texture::parse_header;

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../reference/binaries/TexMod Loader/TexMod/Out")
}

#[test]
fn reproduces_texmod_dump_hashes() {
    let dir = out_dir();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => {
            if std::env::var_os("TEXMOD2_REQUIRE_GOLDEN").is_some() {
                panic!("golden vectors required but {dir:?} is unavailable: {e}");
            }
            eprintln!("TexMod/Out not present; skipping (set TEXMOD2_REQUIRE_GOLDEN=1 to fail)");
            return;
        }
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x.eq_ignore_ascii_case("dds")) == Some(true))
        .collect();
    files.sort();

    let (mut matched, mut tested, mut sentinel) = (0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(want) = name
            .strip_suffix(".dds")
            .and_then(|s| s.rsplit('_').next())
            .and_then(parse_hash)
        else {
            continue;
        };
        let b = std::fs::read(path).unwrap();
        let Ok(info) = parse_header(&b) else { continue };
        if info.width == 0 || info.height == 0 {
            continue;
        }
        let size = texmod_hash_len(info.format.bits_per_pixel(), info.width, info.height);
        if size == 0 || info.data_offset + size > b.len() {
            continue;
        }
        let got = texmod_checksum(&b[info.data_offset..info.data_offset + size]);
        tested += 1;
        if got == want {
            matched += 1;
        } else if want == 0 {
            // TexMod writes 0 for textures it failed to hash; not a vector.
            sentinel += 1;
        } else {
            failures.push(format!("{name}: want=0x{want:08X} got=0x{got:08X}"));
        }
    }

    eprintln!("texmod dump vectors: {matched}/{tested} matched ({sentinel} sentinel-0)");
    assert!(tested > 0, "no DDS vectors found");
    assert!(failures.is_empty(), "mismatches:\n{}", failures.join("\n"));
}
