//! Chaos Mix: transplant a random subset of textures from one game's exported
//! folder onto another running game's texture slots.
//!
//! Safety rules (so a mix cannot brick a game): only slots whose dimensions are
//! known are used, the donor image is resized to the target dimensions, it is
//! encoded in a simple D3D9-compatible DDS format, and at least one mapping is
//! always produced. Normal-map slots (ATI1/ATI2) are skipped.

use crate::convert::{self, DdsOptions, TextureImage};
use crate::error::{Error, Result};
use crate::package::{Package, PackageEntry};
use crate::texture::DdsCodec;
use std::path::{Path, PathBuf};

/// A target texture captured from the running game.
#[derive(Debug, Clone)]
pub struct ChaosTarget {
    pub hash: u32,
    pub width: u32,
    pub height: u32,
    /// `fmt_name` string from the GUI (`DXT1`, `DXT5`, `A8R8G8B8`, ...).
    pub format: String,
}

#[derive(Debug, Clone)]
pub struct ChaosSource {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct ChaosOptions {
    /// Percentage of donor textures to sample (1-100).
    pub source_percent: u32,
    /// Percentage of compatible target slots to replace (1-100).
    pub percent: u32,
    /// Allow rescaling to a matching aspect ratio when no exact-size donor
    /// exists. Exact dimensions are always preferred.
    pub aspect_fallback: bool,
    /// Ignore size/aspect compatibility and stretch any donor onto any target
    /// (normal-map slots are still skipped).
    pub unsafe_mode: bool,
    pub mipmaps: bool,
}

#[derive(Debug, Clone)]
pub struct ChaosResult {
    pub tpf: Vec<u8>,
    /// `(target hash, entry name)` for every replaced slot.
    pub mappings: Vec<(u32, String)>,
    pub sources_available: usize,
    pub targets_compatible: usize,
}

/// Every texture file directly inside `dir` (and subfolders when `recursive`).
pub fn scan_sources(dir: &Path, recursive: bool) -> Result<Vec<ChaosSource>> {
    let mut files = Vec::new();
    collect(dir, recursive, &mut files)?;
    files.sort();
    let mut out = Vec::new();
    for path in files {
        if let Ok(info) = convert::inspect_path(&path) {
            if info.width > 0 && info.height > 0 {
                out.push(ChaosSource {
                    path,
                    width: info.width,
                    height: info.height,
                });
            }
        }
    }
    Ok(out)
}

fn collect(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if recursive {
                collect(&path, true, out)?;
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        if convert::is_texture_ext(ext) {
            out.push(path);
        }
    }
    Ok(())
}

/// Generate a `.tpf` that maps random donor images onto random compatible target
/// slots.
pub fn generate(
    sources: &[ChaosSource],
    targets: &[ChaosTarget],
    options: &ChaosOptions,
    seed: u64,
    comment: Option<&str>,
) -> Result<ChaosResult> {
    let sources: Vec<&ChaosSource> = sources
        .iter()
        .filter(|s| s.width > 0 && s.height > 0)
        .collect();
    if sources.is_empty() {
        return Err(Error::Tpf("Chaos Mix: no donor textures found".into()));
    }
    let targets: Vec<&ChaosTarget> = targets
        .iter()
        .filter(|t| t.width > 0 && t.height > 0 && !is_normal_map(&t.format))
        .collect();
    if targets.is_empty() {
        return Err(Error::Tpf(
            "Chaos Mix: the target game has no compatible captured textures".into(),
        ));
    }
    let percent = options.percent.clamp(1, 100);
    let source_percent = options.source_percent.clamp(1, 100);
    let mut rng = SplitMix64::new(seed ^ 0x9E37_79B9_7F4A_7C15);
    let mut donor_order: Vec<usize> = (0..sources.len()).collect();
    shuffle(&mut donor_order, &mut rng);
    let donor_count = (sources.len() * source_percent as usize)
        .div_ceil(100)
        .max(1);
    let donors: Vec<&ChaosSource> = donor_order
        .into_iter()
        .take(donor_count)
        .map(|i| sources[i])
        .collect();
    let compatible: Vec<&ChaosTarget> = targets
        .iter()
        .copied()
        .filter(|t| {
            options.unsafe_mode
                || donors
                    .iter()
                    .any(|s| s.width == t.width && s.height == t.height)
                || (options.aspect_fallback
                    && donors
                        .iter()
                        .any(|s| same_aspect(t.width, t.height, s.width, s.height)))
        })
        .collect();
    if compatible.is_empty() {
        return Err(Error::Tpf(
            "Chaos Mix: no donor/target pair passes the size or aspect-ratio check".into(),
        ));
    }

    let mut order: Vec<usize> = (0..compatible.len()).collect();
    shuffle(&mut order, &mut rng);
    let count = (compatible.len() * percent as usize).div_ceil(100).max(1);
    let chosen: Vec<&ChaosTarget> = order
        .into_iter()
        .take(count)
        .map(|i| compatible[i])
        .collect();

    let mut entries = Vec::new();
    let mut mappings = Vec::new();
    for (n, target) in chosen.iter().enumerate() {
        let exact: Vec<&ChaosSource> = donors
            .iter()
            .copied()
            .filter(|s| s.width == target.width && s.height == target.height)
            .collect();
        let aspect: Vec<&ChaosSource> = donors
            .iter()
            .copied()
            .filter(|s| same_aspect(target.width, target.height, s.width, s.height))
            .collect();
        let pool = if !exact.is_empty() {
            &exact
        } else if options.aspect_fallback && !aspect.is_empty() {
            &aspect
        } else if options.unsafe_mode {
            &donors
        } else {
            continue;
        };
        let pick = (rng.next() as usize) % pool.len();
        let source = pool[pick];
        let image = match convert::load(&source.path) {
            Ok(img) => img,
            Err(_) => continue,
        };
        let resized = if image.width == target.width && image.height == target.height {
            image
        } else if options.aspect_fallback || options.unsafe_mode {
            convert::resize_exact(&image, target.width, target.height)
        } else {
            continue;
        };
        let codec = codec_for(&target.format);
        let data = encode_target(&resized, codec, options.mipmaps);
        let name = format!("chaos_{n:04}_{:08X}.dds", target.hash);
        entries.push(PackageEntry {
            hash: target.hash,
            name: name.clone(),
            data,
        });
        mappings.push((target.hash, name));
    }
    if entries.is_empty() {
        return Err(Error::Tpf(
            "Chaos Mix: the selected donors could not be decoded".into(),
        ));
    }
    let comment = comment
        .map(|c| c.to_string())
        .unwrap_or_else(|| format!("Chaos Mix {}% — {} texture(s)", percent, entries.len()));
    let package = Package {
        source: None,
        comment: Some(comment),
        entries,
    };
    Ok(ChaosResult {
        tpf: package.to_tpf()?,
        mappings,
        sources_available: donors.len(),
        targets_compatible: compatible.len(),
    })
}

fn encode_target(image: &TextureImage, codec: DdsCodec, mipmaps: bool) -> Vec<u8> {
    convert::encode_dds(image, DdsOptions { codec, mipmaps })
}

fn codec_for(format: &str) -> DdsCodec {
    let f = format.to_ascii_uppercase();
    if f.contains("DXT5") || f.contains("DXT3") || f.contains("DXT2") {
        DdsCodec::Bc3
    } else if f.contains("A8R8G8B8") || f.contains("X8R8G8B8") || f.contains("32-BIT") {
        DdsCodec::Uncompressed
    } else {
        DdsCodec::Bc1
    }
}

fn is_normal_map(format: &str) -> bool {
    let f = format.to_ascii_uppercase();
    f.contains("ATI1") || f.contains("ATI2") || f.contains("BC4") || f.contains("BC5")
}

fn same_aspect(aw: u32, ah: u32, bw: u32, bh: u32) -> bool {
    if aw == 0 || ah == 0 || bw == 0 || bh == 0 {
        return false;
    }
    let a = aw as f64 / ah as f64;
    let b = bw as f64 / bh as f64;
    (a - b).abs() / a.max(b) <= 0.02
}

struct SplitMix64(u64);
impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn shuffle<T>(v: &mut [T], rng: &mut SplitMix64) {
    for i in (1..v.len()).rev() {
        let j = (rng.next() as usize) % (i + 1);
        v.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(dir: &Path, name: &str, w: u32, h: u32, rgba: [u8; 4]) {
        let img = TextureImage::new(
            w,
            h,
            rgba.iter()
                .copied()
                .cycle()
                .take((w * h * 4) as usize)
                .collect(),
        )
        .unwrap();
        let png = convert::encode_image(&img, "png").unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    }

    #[test]
    fn mixes_pairs_and_keeps_target_dimensions() {
        let dir = std::env::temp_dir().join(format!("texmod2-chaos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, "a.png", 8, 8, [200, 20, 20, 255]);
        save(&dir, "b.png", 16, 8, [20, 200, 20, 255]);
        let sources = scan_sources(&dir, false).unwrap();
        assert_eq!(sources.len(), 2);
        let targets = vec![
            ChaosTarget {
                hash: 1,
                width: 8,
                height: 8,
                format: "DXT1".into(),
            },
            ChaosTarget {
                hash: 2,
                width: 64,
                height: 32,
                format: "DXT5".into(),
            },
            ChaosTarget {
                hash: 3,
                width: 64,
                height: 64,
                format: "ATI2".into(),
            },
        ];
        let result = generate(
            &sources,
            &targets,
            &ChaosOptions {
                source_percent: 100,
                percent: 100,
                aspect_fallback: true,
                unsafe_mode: false,
                mipmaps: false,
            },
            42,
            Some("test"),
        )
        .unwrap();
        assert!(!result.mappings.is_empty());
        let pkg = Package::from_tpf_bytes(&result.tpf).unwrap();
        assert_eq!(pkg.entries.len(), result.mappings.len());
        for e in &pkg.entries {
            let info = crate::texture::parse_header(&e.data).unwrap();
            let want = targets.iter().find(|t| t.hash == e.hash).unwrap();
            assert_eq!((info.width, info.height), (want.width, want.height));
        }
        assert!(
            !pkg.entries.iter().any(|e| e.hash == 3),
            "normal maps must be skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn never_returns_an_empty_package() {
        let sources = vec![ChaosSource {
            path: PathBuf::from("nope"),
            width: 4,
            height: 4,
        }];
        let targets = vec![ChaosTarget {
            hash: 1,
            width: 4,
            height: 4,
            format: "DXT1".into(),
        }];
        assert!(generate(
            &sources,
            &targets,
            &ChaosOptions {
                source_percent: 100,
                percent: 1,
                aspect_fallback: false,
                unsafe_mode: false,
                mipmaps: false
            },
            1,
            None
        )
        .is_err());
    }

    #[test]
    fn unsafe_mode_ignores_size_and_aspect_ratio() {
        let dir = std::env::temp_dir().join(format!("texmod2-chaos-unsafe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, "wide.png", 16, 4, [200, 20, 20, 255]);
        let sources = scan_sources(&dir, false).unwrap();
        let targets = vec![ChaosTarget {
            hash: 9,
            width: 64,
            height: 64,
            format: "DXT1".into(),
        }];
        let safe = generate(
            &sources,
            &targets,
            &ChaosOptions {
                source_percent: 100,
                percent: 100,
                aspect_fallback: true,
                unsafe_mode: false,
                mipmaps: false,
            },
            7,
            None,
        );
        assert!(safe.is_err());
        let result = generate(
            &sources,
            &targets,
            &ChaosOptions {
                source_percent: 100,
                percent: 100,
                aspect_fallback: false,
                unsafe_mode: true,
                mipmaps: false,
            },
            7,
            None,
        )
        .unwrap();
        let pkg = Package::from_tpf_bytes(&result.tpf).unwrap();
        let info = crate::texture::parse_header(&pkg.entries[0].data).unwrap();
        assert_eq!((info.width, info.height), (64, 64));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
