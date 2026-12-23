//! Package model shared by the CLI, host, and GUI.
//!
//! TexMod2 reads the original `.tpf` format as well as the two loose formats
//! uMod popularised: a plain `.zip` mod (an optional `texmod.def`, textures with
//! `*_0xHASH.ext` names, optional `Comment.txt`) and a single texture file whose
//! name carries the target hash. All of them become the same [`Package`] model,
//! so the backend, GUI, and CLI only deal with one type.

use crate::convert;
use crate::def::{self, DefEntry};
use crate::error::{Error, Result};
use crate::hash::format_hash;
use crate::tpf;
use crate::zip::{self, ZipEntry, ZipMeta};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One replacement texture inside a package.
#[derive(Debug, Clone)]
pub struct PackageEntry {
    /// Hash of the *original* target texture that this data replaces.
    pub hash: u32,
    /// Archive entry name (also the def-relative path).
    pub name: String,
    /// Replacement texture bytes (usually a DDS, but PNG/JPEG/BMP/TGA are valid
    /// because the replacement path goes through D3DX's content sniffing).
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Package {
    pub source: Option<PathBuf>,
    pub comment: Option<String>,
    pub entries: Vec<PackageEntry>,
}

/// Where a package was loaded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Tpf,
    Zip,
    Texture,
}

impl Package {
    /// Load any supported package/file: `.tpf`, `.zip`, or one texture whose name
    /// carries its target hash (`NAME_0xHASH.dds`).
    pub fn from_path(path: &Path) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "tpf" => Self::from_tpf(path),
            "zip" => {
                let bytes = std::fs::read(path)?;
                let mut pkg = match Self::from_zip_bytes(&bytes) {
                    Ok(p) => p,
                    Err(first) => {
                        // A renamed TPF is a surprisingly common support case.
                        Self::from_tpf_bytes(&bytes).map_err(|_| first)?
                    }
                };
                pkg.source = Some(path.to_path_buf());
                Ok(pkg)
            }
            e if convert::is_texture_ext(e) => {
                let bytes = std::fs::read(path)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("texture");
                let mut pkg = Self::from_texture_bytes(name, &bytes)?;
                pkg.source = Some(path.to_path_buf());
                Ok(pkg)
            }
            other => Err(Error::Tpf(format!(
                "unsupported package type '.{other}' (use .tpf, .zip or a hash-named texture)"
            ))),
        }
    }

    /// The package's source kind (based on its path/contents).
    pub fn kind(&self) -> PackageKind {
        match self
            .source
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("tpf") => PackageKind::Tpf,
            Some("zip") => PackageKind::Zip,
            _ => PackageKind::Texture,
        }
    }

    pub fn from_tpf(path: &Path) -> Result<Self> {
        // In-place XOR (no second full-file copy): peak memory matters in the
        // 32-bit game process, which loads packages sent by the host.
        let mut plain = std::fs::read(path)?;
        tpf::xor_in_place(&mut plain);
        let zentries = tpf::read_entries_plain(&plain)?;
        let comment = tpf::read_comment_plain(&plain);
        let entries = Self::entries_from_archive(zentries)?;
        Ok(Package {
            source: Some(path.to_path_buf()),
            comment,
            entries,
        })
    }

    pub fn from_tpf_bytes(bytes: &[u8]) -> Result<Self> {
        let mut plain = bytes.to_vec();
        tpf::xor_in_place(&mut plain);
        let zentries = tpf::read_entries_plain(&plain)?;
        let comment = tpf::read_comment_plain(&plain);
        let entries = Self::entries_from_archive(zentries)?;
        Ok(Package {
            source: None,
            comment,
            entries,
        })
    }

    /// Read a plain (uMod-style) ZIP package.
    ///
    /// Supported layouts, in order:
    /// 1. a `texmod.def` mapping hashes to files in the archive;
    /// 2. no def: texture entries whose names carry `0xHASH`;
    /// 3. a `Comment.txt` (or the ZIP EOCD comment) becomes the package comment.
    pub fn from_zip_bytes(bytes: &[u8]) -> Result<Self> {
        let zentries =
            zip::read(bytes, None).or_else(|_| zip::read(bytes, Some(&tpf::TPF_PASSWORD)))?;
        let comment = zentries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case("comment.txt"))
            .map(|e| String::from_utf8_lossy(&e.data).trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| zip::read_comment(bytes));
        let entries = Self::entries_from_archive(zentries)?;
        Ok(Package {
            source: None,
            comment,
            entries,
        })
    }

    /// A single texture file. Its name must carry the target hash.
    pub fn from_texture_bytes(file_name: &str, data: &[u8]) -> Result<Self> {
        let hash = DefEntry::hash_from_filename(file_name).ok_or_else(|| {
            Error::Tpf(format!(
                "'{file_name}' has no target hash; rename it like 'texture_0x1234ABCD.dds'"
            ))
        })?;
        Ok(Package {
            source: None,
            comment: None,
            entries: vec![PackageEntry {
                hash,
                name: file_name.to_string(),
                data: data.to_vec(),
            }],
        })
    }

    /// Move archive entry data into the package instead of cloning it: a
    /// 236 MB TPF inflates to ~460 MB of textures, and the 32-bit game process
    /// cannot afford two copies of every replacement.
    fn entries_from_archive(mut zentries: Vec<ZipEntry>) -> Result<Vec<PackageEntry>> {
        let defs = zentries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case("texmod.def"))
            .map(|d| def::parse(&String::from_utf8_lossy(&d.data)))
            .transpose()?;
        let mut entries = Vec::new();
        if let Some(defs) = defs {
            for d in defs {
                let want = tpf::normalize_entry_name(&d.path);
                if let Some(z) = zentries
                    .iter_mut()
                    .find(|z| tpf::normalize_entry_name(&z.name).eq_ignore_ascii_case(&want))
                {
                    entries.push(PackageEntry {
                        hash: d.hash,
                        name: z.name.clone(),
                        data: std::mem::take(&mut z.data),
                    });
                }
            }
        }
        if entries.is_empty() {
            for z in zentries {
                if z.name.eq_ignore_ascii_case("texmod.def")
                    || z.name.eq_ignore_ascii_case("comment.txt")
                {
                    continue;
                }
                let ext = Path::new(&z.name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default();
                if !convert::is_texture_ext(ext) {
                    continue;
                }
                if let Some(hash) = DefEntry::hash_from_filename(&z.name) {
                    entries.push(PackageEntry {
                        hash,
                        name: z.name,
                        data: z.data,
                    });
                }
            }
        }
        Ok(entries)
    }

    /// Serialize this package to TPF bytes (a fresh `texmod.def` plus textures).
    pub fn to_tpf(&self) -> Result<Vec<u8>> {
        let mut zentries: Vec<ZipEntry> = Vec::new();
        let mut def_text = String::new();
        for e in &self.entries {
            def_text.push_str(&format_hash(e.hash));
            def_text.push('|');
            def_text.push_str(&tpf::normalize_entry_name(&e.name));
            def_text.push('\n');
            if !zentries.iter().any(|z| z.name == e.name) {
                zentries.push(ZipEntry::new(e.name.clone(), e.data.clone()));
            }
        }
        zentries.insert(0, ZipEntry::new("texmod.def", def_text.into_bytes()));
        tpf::write_entries(&zentries, self.comment.as_deref())
    }

    /// Serialize this package as a plain uMod-compatible ZIP mod.
    pub fn to_zip(&self) -> Result<Vec<u8>> {
        let mut zentries: Vec<ZipEntry> = Vec::new();
        let mut def_text = String::new();
        for e in &self.entries {
            def_text.push_str(&format_hash(e.hash));
            def_text.push('|');
            def_text.push_str(&tpf::normalize_entry_name(&e.name));
            def_text.push('\n');
            if !zentries.iter().any(|z| z.name == e.name) {
                zentries.push(ZipEntry::new(e.name.clone(), e.data.clone()));
            }
        }
        zentries.insert(0, ZipEntry::new("texmod.def", def_text.into_bytes()));
        if let Some(c) = &self.comment {
            if !c.trim().is_empty() {
                zentries.push(ZipEntry::new("Comment.txt", c.as_bytes().to_vec()));
            }
        }
        zip::write(&zentries, None, true)
    }

    /// Extract every entry plus a manifest to `dir`. Returns the number of
    /// textures written and the manifest path.
    pub fn extract_to(&self, dir: &Path) -> Result<(usize, PathBuf)> {
        std::fs::create_dir_all(dir)?;
        let mut manifest = String::new();
        let mut count = 0;
        for e in &self.entries {
            let rel = safe_relative(&e.name)
                .ok_or_else(|| Error::Tpf(format!("unsafe package path '{}'", e.name)))?;
            let dest = dir.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, &e.data)?;
            manifest.push_str(&format_hash(e.hash));
            manifest.push('|');
            manifest.push_str(&rel.to_string_lossy().replace('\\', "/"));
            manifest.push('\n');
            count += 1;
        }
        let manifest_path = dir.join("texmod.def");
        std::fs::write(&manifest_path, manifest)?;
        if let Some(c) = &self.comment {
            let _ = std::fs::write(dir.join("Comment.txt"), c);
        }
        Ok((count, manifest_path))
    }

    /// Total replacement payload size in bytes.
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.data.len() as u64).sum()
    }

    /// Hashes that appear more than once inside this package. The first entry
    /// wins at load time, so the later ones are dead weight.
    pub fn duplicate_hashes(&self) -> Vec<u32> {
        let mut seen = HashSet::new();
        let mut dups = HashSet::new();
        for e in &self.entries {
            if !seen.insert(e.hash) {
                dups.insert(e.hash);
            }
        }
        let mut out: Vec<u32> = dups.into_iter().collect();
        out.sort_unstable();
        out
    }
}

/// A hash claimed by more than one enabled package. First package (top of the
/// list) wins, exactly like TexMod; the conflict is surfaced so users know a
/// lower package is being masked.
#[derive(Debug, Clone)]
pub struct PackageConflict {
    pub hash: u32,
    pub owners: Vec<String>,
}

/// Cheap package metadata: archive directory + `texmod.def` only. Unlike
/// [`Package::from_path`] this never inflates texture data, so the GUI can list
/// a 200 MB package instantly.
#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub kind: PackageKind,
    pub comment: Option<String>,
    /// Hash -> archive file mappings (entries whose file is missing are omitted
    /// and listed in `missing`).
    pub mappings: Vec<DefEntry>,
    /// Texture files actually present in the package.
    pub file_count: usize,
    /// Total uncompressed payload size of those files.
    pub total_bytes: u64,
    /// Hashes mapped more than once (later mappings never win).
    pub duplicate_hashes: Vec<u32>,
    /// Def paths with no archive entry.
    pub missing: Vec<String>,
}

impl Package {
    /// Read package metadata without inflating texture data.
    pub fn inspect_path(path: &Path) -> Result<PackageInfo> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "tpf" => {
                let reader = tpf::TpfReader::open_file(path)?;
                let metas = reader.entries()?;
                let comment = reader.comment();
                let def_text = reader.def_text()?;
                Ok(info_from_metas(
                    PackageKind::Tpf,
                    comment,
                    def_text.as_deref(),
                    &metas,
                )?)
            }
            "zip" => {
                let bytes = std::fs::read(path)?;
                let metas = zip::list(&bytes)?;
                let comment = zip_read_text(&bytes, "Comment.txt")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| zip::read_comment(&bytes));
                let def_text = zip_read_text(&bytes, "texmod.def");
                Ok(info_from_metas(
                    PackageKind::Zip,
                    comment,
                    def_text.as_deref(),
                    &metas,
                )?)
            }
            e if convert::is_texture_ext(e) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("texture");
                let size = std::fs::metadata(path)?.len();
                let mappings: Vec<DefEntry> = DefEntry::hash_from_filename(name)
                    .map(|hash| DefEntry {
                        hash,
                        path: name.to_string(),
                    })
                    .into_iter()
                    .collect();
                if mappings.is_empty() {
                    return Err(Error::Tpf(format!(
                        "'{name}' has no target hash; rename it like 'texture_0x1234ABCD.dds'"
                    )));
                }
                Ok(PackageInfo {
                    kind: PackageKind::Texture,
                    comment: None,
                    mappings,
                    file_count: 1,
                    total_bytes: size,
                    duplicate_hashes: Vec::new(),
                    missing: Vec::new(),
                })
            }
            other => Err(Error::Tpf(format!(
                "unsupported package type '.{other}' (use .tpf, .zip or a hash-named texture)"
            ))),
        }
    }
}

fn zip_read_text(bytes: &[u8], name: &str) -> Option<String> {
    let entry = zip::read_named(bytes, name, None)
        .ok()
        .flatten()
        .or_else(|| {
            zip::read_named(bytes, name, Some(&tpf::TPF_PASSWORD))
                .ok()
                .flatten()
        })?;
    Some(String::from_utf8_lossy(&entry.data).into_owned())
}

fn mappings_from_names(metas: &[ZipMeta]) -> Vec<DefEntry> {
    let mut mappings = Vec::new();
    for m in metas {
        if m.name.eq_ignore_ascii_case("texmod.def")
            || m.name.eq_ignore_ascii_case("comment.txt")
            || m.name.ends_with('/')
        {
            continue;
        }
        let ext = Path::new(&m.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        if !convert::is_texture_ext(ext) {
            continue;
        }
        if let Some(hash) = DefEntry::hash_from_filename(&m.name) {
            mappings.push(DefEntry {
                hash,
                path: m.name.clone(),
            });
        }
    }
    mappings
}

fn info_from_metas(
    kind: PackageKind,
    comment: Option<String>,
    def_text: Option<&str>,
    metas: &[ZipMeta],
) -> Result<PackageInfo> {
    let file_count = metas
        .iter()
        .filter(|m| !m.name.eq_ignore_ascii_case("texmod.def") && !m.name.ends_with('/'))
        .count();
    let total_bytes: u64 = metas
        .iter()
        .filter(|m| !m.name.eq_ignore_ascii_case("texmod.def") && !m.name.ends_with('/'))
        .map(|m| m.uncomp_size as u64)
        .sum();
    let names: HashSet<String> = metas
        .iter()
        .map(|m| tpf::normalize_entry_name(&m.name).to_ascii_lowercase())
        .collect();
    let mut missing = Vec::new();
    let mut mappings: Vec<DefEntry> = Vec::new();
    let defs = match def_text {
        Some(text) => Some(def::parse(text)?),
        None => None,
    };
    match defs {
        Some(defs) => {
            for d in defs {
                let want = tpf::normalize_entry_name(&d.path);
                if names.contains(&want.to_ascii_lowercase()) {
                    mappings.push(DefEntry {
                        hash: d.hash,
                        path: want,
                    });
                } else {
                    missing.push(d.path);
                }
            }
            // A def that points only at absent files still leaves a usable
            // hash-named layout; fall back to it instead of reporting an empty
            // package.
            if mappings.is_empty() {
                mappings = mappings_from_names(metas);
            }
        }
        None => mappings = mappings_from_names(metas),
    }
    let mut seen = HashSet::new();
    let mut duplicate_hashes = Vec::new();
    for d in &mappings {
        if !seen.insert(d.hash) && !duplicate_hashes.contains(&d.hash) {
            duplicate_hashes.push(d.hash);
        }
    }
    duplicate_hashes.sort_unstable();
    Ok(PackageInfo {
        kind,
        comment,
        mappings,
        file_count,
        total_bytes,
        duplicate_hashes,
        missing,
    })
}

/// Find hashes claimed by two or more packages, preserving package order.
pub fn conflicts(packages: &[Package]) -> Vec<PackageConflict> {
    let mut by_hash: HashMap<u32, Vec<String>> = HashMap::new();
    for (i, p) in packages.iter().enumerate() {
        let label = p
            .source
            .as_ref()
            .and_then(|s| s.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("package {i}"));
        for e in &p.entries {
            let owners = by_hash.entry(e.hash).or_default();
            if !owners.iter().any(|o| o == &label) {
                owners.push(label.clone());
            }
        }
    }
    let mut out: Vec<PackageConflict> = by_hash
        .into_iter()
        .filter(|(_, owners)| owners.len() > 1)
        .map(|(hash, owners)| PackageConflict { hash, owners })
        .collect();
    out.sort_by_key(|c| c.hash);
    out
}

/// Merge packages into one, first package wins on hash conflicts. This is the
/// "combine my mods into one .tpf" workflow.
pub fn merge(packages: &[Package], comment: Option<&str>) -> Package {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for p in packages {
        for e in &p.entries {
            if seen.insert(e.hash) {
                entries.push(e.clone());
            }
        }
    }
    let comment = comment
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| packages.iter().find_map(|p| p.comment.clone()));
    Package {
        source: None,
        comment,
        entries,
    }
}

fn safe_relative(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        out.push(part);
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(entries: Vec<ZipEntry>) -> Vec<u8> {
        zip::write(&entries, None, true).unwrap()
    }

    #[test]
    fn package_round_trip() {
        let pkg = Package {
            source: None,
            comment: Some("round trip".into()),
            entries: vec![
                PackageEntry {
                    hash: 0x4872_89A3,
                    name: "tex/a.dds".into(),
                    data: vec![1u8; 1024],
                },
                PackageEntry {
                    hash: 0x1122_3344,
                    name: "b.dds".into(),
                    data: vec![2u8; 512],
                },
            ],
        };
        let bytes = pkg.to_tpf().unwrap();
        let back = Package::from_tpf_bytes(&bytes).unwrap();
        assert_eq!(back.entries.len(), 2);
        assert_eq!(back.entries[0].hash, 0x4872_89A3);
        assert_eq!(back.entries[0].data, vec![1u8; 1024]);
        assert_eq!(back.comment.as_deref(), Some("round trip"));
    }

    #[test]
    fn reads_zip_with_def_and_comment() {
        let z = zip_with(vec![
            ZipEntry::new("texmod.def", b"0x11223344|textures/car.dds\n".to_vec()),
            ZipEntry::new("textures/car.dds", vec![7u8; 64]),
            ZipEntry::new("Comment.txt", b"My car mod".to_vec()),
        ]);
        let p = Package::from_zip_bytes(&z).unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].hash, 0x1122_3344);
        assert_eq!(p.entries[0].data, vec![7u8; 64]);
        assert_eq!(p.comment.as_deref(), Some("My car mod"));
    }

    #[test]
    fn reads_zip_without_def_by_hash_names() {
        let z = zip_with(vec![
            ZipEntry::new("car_0x11223344.dds", vec![7u8; 8]),
            ZipEntry::new("readme.txt", b"ignore".to_vec()),
        ]);
        let p = Package::from_zip_bytes(&z).unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].hash, 0x1122_3344);
    }

    #[test]
    fn reads_single_texture_by_name() {
        let p = Package::from_texture_bytes("car_0xABCD1234.dds", &[9u8; 16]).unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].hash, 0xABCD_1234);
        assert!(Package::from_texture_bytes("car.dds", &[9u8; 16]).is_err());
    }

    #[test]
    fn merge_keeps_first_and_reports_conflicts() {
        let a = Package {
            entries: vec![PackageEntry {
                hash: 1,
                name: "a.dds".into(),
                data: vec![1],
            }],
            ..Default::default()
        };
        let b = Package {
            entries: vec![
                PackageEntry {
                    hash: 1,
                    name: "b.dds".into(),
                    data: vec![2],
                },
                PackageEntry {
                    hash: 2,
                    name: "c.dds".into(),
                    data: vec![3],
                },
            ],
            ..Default::default()
        };
        let merged = merge(&[a.clone(), b.clone()], Some("both"));
        assert_eq!(merged.entries.len(), 2);
        assert_eq!(merged.entries[0].data, vec![1]);
        let c = conflicts(&[a, b]);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].hash, 1);
        assert_eq!(c[0].owners.len(), 2);
    }

    #[test]
    fn zip_round_trip_and_extract() {
        let p = Package {
            comment: Some("hello".into()),
            entries: vec![PackageEntry {
                hash: 0x0102_0304,
                name: "dir/t_0x01020304.dds".into(),
                data: vec![4u8; 32],
            }],
            ..Default::default()
        };
        let z = p.to_zip().unwrap();
        let back = Package::from_zip_bytes(&z).unwrap();
        assert_eq!(back.entries.len(), 1);
        assert_eq!(back.comment.as_deref(), Some("hello"));

        let dir = std::env::temp_dir().join(format!("texmod2-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (n, manifest) = p.extract_to(&dir).unwrap();
        assert_eq!(n, 1);
        assert!(dir.join("dir/t_0x01020304.dds").is_file());
        let text = std::fs::read_to_string(manifest).unwrap();
        assert!(text.contains("0x01020304|dir/t_0x01020304.dds"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsafe_extract_paths() {
        assert!(safe_relative("../evil.dds").is_none());
        assert!(safe_relative("C:/evil.dds").is_none());
        assert!(safe_relative("fine/ok.dds").is_some());
    }

    #[test]
    fn inspects_tpf_metadata_without_inflating_textures() {
        let entries = vec![
            ZipEntry::new(
                "texmod.def",
                b"0x00000001|shared.dds\n0x00000002|shared.dds\n0x00000003|gone.dds\n".to_vec(),
            ),
            ZipEntry::new("shared.dds", vec![9u8; 1234]),
        ];
        let tpf = tpf::write_entries(&entries, Some("shared file")).unwrap();
        let dir = std::env::temp_dir().join(format!("texmod2-inspect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.tpf");
        std::fs::write(&path, &tpf).unwrap();

        let info = Package::inspect_path(&path).unwrap();
        assert_eq!(info.kind, PackageKind::Tpf);
        assert_eq!(info.mappings.len(), 2);
        assert_eq!(info.file_count, 1);
        assert_eq!(info.total_bytes, 1234);
        assert_eq!(info.comment.as_deref(), Some("shared file"));
        assert_eq!(info.missing, vec!["gone.dds".to_string()]);
        assert!(info.duplicate_hashes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
