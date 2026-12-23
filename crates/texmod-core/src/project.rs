//! A **build project**: a folder of texture files plus a manifest that binds
//! each texture hash to a file. This is the "proper filenames" flow — you can
//! name the files whatever you like (`engine_block.dds`, `car_paint.png`, …)
//! and the manifest (`texmod.def` / `texmod.log`, `0xHASH|file`) keeps the link
//! back to the hash.
//!
//! TexMod veterans keep the exact same `.def`/`.log` format; newcomers get a
//! folder they can freely rename files in without losing which hash each file
//! replaces.

use crate::def::{self, DefEntry};
use crate::error::{Error, Result};
use std::path::{Path, PathBuf};

/// A folder + manifest being prepared for a package build.
pub struct Project {
    /// The folder the textures live in.
    pub dir: PathBuf,
    /// The manifest file (`texmod.def` by default, or an existing `.def`/`.log`).
    pub manifest: PathBuf,
    /// The current hash → file mapping.
    pub entries: Vec<DefEntry>,
}

impl Project {
    /// Open `dir`: read an existing `texmod.def`/`texmod.log` (or the first
    /// `.def`/`.log`) if present, otherwise infer entries from hash-named files.
    pub fn open(dir: &Path) -> Result<Self> {
        let manifest = find_manifest(dir).unwrap_or_else(|| dir.join("texmod.def"));
        let entries = if manifest.exists() {
            let text = std::fs::read_to_string(&manifest)
                .map_err(|e| Error::Def(format!("read '{}': {e}", manifest.display())))?;
            def::parse(&text)?
        } else {
            def::entries_from_dir(dir)?
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            manifest,
            entries,
        })
    }

    /// Open `dir` using **only** the hash-named filenames (ignore any manifest),
    /// for when the user declines a detected `.def`/`.log`.
    pub fn from_folder(dir: &Path) -> Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
            manifest: dir.join("texmod.def"),
            entries: def::entries_from_dir(dir)?,
        })
    }

    /// The manifest this folder would use, if any (`texmod.def`/`texmod.log`/…).
    pub fn detected_manifest(dir: &Path) -> Option<PathBuf> {
        find_manifest(dir)
    }

    /// Write the manifest (`0xHASH|path` lines) to disk.
    pub fn save(&self) -> Result<()> {
        std::fs::write(&self.manifest, def::serialize(&self.entries))
            .map_err(|e| Error::Def(format!("write '{}': {e}", self.manifest.display())))
    }

    /// Rename the file for `hash` to `new_stem` (keeping its extension) and
    /// update the manifest. Returns the new manifest-relative path.
    pub fn rename(&mut self, hash: u32, new_stem: &str) -> Result<String> {
        let new_stem = sanitize_stem(new_stem)?;
        let idx = self
            .entries
            .iter()
            .position(|e| e.hash == hash)
            .ok_or_else(|| Error::Def(format!("no entry for 0x{hash:08X}")))?;
        let old_rel = self.entries[idx].path.clone();
        let old_abs = resolve_rel(&self.dir, &old_rel);
        let ext = old_abs
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("dds");
        let new_name = format!("{new_stem}.{ext}");
        let new_rel = replace_file_name(&old_rel, &new_name);
        let new_abs = resolve_rel(&self.dir, &new_rel);
        if old_abs.exists() && old_abs != new_abs {
            if new_abs.exists() {
                return Err(Error::Def(format!(
                    "'{}' already exists",
                    new_abs.display()
                )));
            }
            std::fs::rename(&old_abs, &new_abs)
                .map_err(|e| Error::Def(format!("rename '{}': {e}", old_abs.display())))?;
        }
        self.entries[idx].path = new_rel.clone();
        self.save()?;
        Ok(new_rel)
    }

    /// Build a `.tpf` from this project.
    pub fn build(&self, comment: Option<&str>) -> Result<Vec<u8>> {
        crate::tpf::build_from_def(&self.entries, &self.dir, comment)
    }

    /// Build with texture conversion options (e.g. auto-compress PNGs to DDS).
    pub fn build_with(
        &self,
        comment: Option<&str>,
        options: crate::tpf::BuildOptions,
    ) -> Result<Vec<u8>> {
        crate::tpf::build_from_def_with(&self.entries, &self.dir, comment, options)
    }

    /// Convert one entry to another texture format, writing the converted file and
    /// updating the manifest. Unlike [`Self::set_extension`] this actually
    /// re-encodes the pixels (DDS <-> PNG/BMP/TGA/JPEG), so it is safe to use for
    /// editing round-trips.
    pub fn convert(
        &mut self,
        hash: u32,
        new_ext: &str,
        options: crate::convert::DdsOptions,
    ) -> Result<crate::convert::Converted> {
        let new_ext = new_ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if new_ext.is_empty() || !new_ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(Error::Def(format!("invalid extension '{new_ext}'")));
        }
        let idx = self
            .entries
            .iter()
            .position(|e| e.hash == hash)
            .ok_or_else(|| Error::Def(format!("no entry for 0x{hash:08X}")))?;
        let old_rel = self.entries[idx].path.clone();
        let old_abs = resolve_rel(&self.dir, &old_rel);
        if !old_abs.is_file() {
            return Err(Error::Def(format!(
                "'{}' does not exist",
                old_abs.display()
            )));
        }
        let stem = old_abs
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("texture");
        let new_rel = replace_file_name(&old_rel, &format!("{stem}.{new_ext}"));
        let new_abs = resolve_rel(&self.dir, &new_rel);
        if old_abs != new_abs && new_abs.exists() {
            return Err(Error::Def(format!(
                "'{}' already exists",
                new_abs.display()
            )));
        }
        let converted = crate::convert::convert_file(&old_abs, &new_abs, options)?;
        if old_abs != new_abs {
            std::fs::remove_file(&old_abs)?;
        }
        self.entries[idx].path = new_rel;
        self.save()?;
        Ok(converted)
    }

    /// Write a separate alpha mask for one PNG entry and remove alpha from the
    /// texture itself (the TexModTools `splitAlpha` workflow). Returns the mask
    /// path when the texture had transparency.
    pub fn split_alpha(&self, hash: u32) -> Result<Option<PathBuf>> {
        let idx = self
            .entries
            .iter()
            .position(|e| e.hash == hash)
            .ok_or_else(|| Error::Def(format!("no entry for 0x{hash:08X}")))?;
        crate::convert::split_alpha(&resolve_rel(&self.dir, &self.entries[idx].path))
    }

    /// Hashes listed more than once in the manifest (later ones are ignored).
    pub fn duplicate_hashes(&self) -> Vec<u32> {
        let mut seen = std::collections::HashSet::new();
        let mut dups = std::collections::HashSet::new();
        for e in &self.entries {
            if !seen.insert(e.hash) {
                dups.insert(e.hash);
            }
        }
        let mut out: Vec<u32> = dups.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Manifest paths whose file is missing.
    pub fn missing_files(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| !resolve_rel(&self.dir, &e.path).is_file())
            .map(|e| e.path.clone())
            .collect()
    }

    /// Change a file's extension (a deliberate "convert" action): rename to
    /// `<stem>.<new_ext>` and update the manifest.
    pub fn set_extension(&mut self, hash: u32, new_ext: &str) -> Result<String> {
        let new_ext = new_ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if new_ext.is_empty() || !new_ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(Error::Def(format!("invalid extension '{new_ext}'")));
        }
        let idx = self
            .entries
            .iter()
            .position(|e| e.hash == hash)
            .ok_or_else(|| Error::Def(format!("no entry for 0x{hash:08X}")))?;
        let old_rel = self.entries[idx].path.clone();
        let old_abs = resolve_rel(&self.dir, &old_rel);
        let stem = old_abs
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("texture");
        let new_rel = replace_file_name(&old_rel, &format!("{stem}.{new_ext}"));
        let new_abs = resolve_rel(&self.dir, &new_rel);
        if old_abs.exists() && old_abs != new_abs {
            if new_abs.exists() {
                return Err(Error::Def(format!(
                    "'{}' already exists",
                    new_abs.display()
                )));
            }
            std::fs::rename(&old_abs, &new_abs)
                .map_err(|e| Error::Def(format!("rename '{}': {e}", old_abs.display())))?;
        }
        self.entries[idx].path = new_rel.clone();
        self.save()?;
        Ok(new_rel)
    }
}

/// Import a `.tpf`/`.zip`/single-texture mod into `dir` as an editable project:
/// every replacement is extracted with its original name plus a `texmod.def`
/// manifest, then the folder is opened as a [`Project`].
pub fn import_package(package: &Path, dir: &Path) -> Result<Project> {
    let pkg = crate::package::Package::from_path(package)?;
    if pkg.entries.is_empty() {
        return Err(Error::Tpf(format!(
            "'{}' contains no replacement textures",
            package.display()
        )));
    }
    pkg.extract_to(dir)?;
    Project::open(dir)
}

/// Find a project manifest in `dir`: `texmod.def`, `texmod.log`, else the first
/// `*.def`/`*.log` file (sorted for determinism).
pub fn find_manifest(dir: &Path) -> Option<PathBuf> {
    for name in ["texmod.def", "texmod.log"] {
        let p = dir.join(name);
        if p.exists() {
            return Some(p);
        }
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut cands: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.to_ascii_lowercase())
                        .as_deref(),
                    Some("def") | Some("log")
                )
        })
        .collect();
    cands.sort();
    cands.into_iter().next()
}

fn resolve_rel(dir: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    }
}

/// Keep the directory part of `rel`, swap the final component for `new_name`.
fn replace_file_name(rel: &str, new_name: &str) -> String {
    let norm = rel.replace('\\', "/");
    match norm.rsplit_once('/') {
        Some((d, _)) => format!("{d}/{new_name}"),
        None => new_name.to_string(),
    }
}

/// Reject empty names and Windows-invalid characters.
fn sanitize_stem(s: &str) -> Result<String> {
    let s = s.trim();
    if s.is_empty() {
        return Err(Error::Def("name is empty".into()));
    }
    if s.chars().any(|c| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
    }) {
        return Err(Error::Def(format!("invalid character in name '{s}'")));
    }
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("texmod2-proj-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn open_infers_then_rename_updates_manifest() {
        let dir = tmp("rename");
        std::fs::write(dir.join("0x11223344.dds"), vec![1u8; 32]).unwrap();
        std::fs::write(dir.join("0x55667788.dds"), vec![2u8; 32]).unwrap();

        let mut p = Project::open(&dir).unwrap();
        assert_eq!(p.entries.len(), 2);
        assert!(p.manifest.ends_with("texmod.def"));

        let new_rel = p.rename(0x1122_3344, "engine_block").unwrap();
        assert_eq!(new_rel, "engine_block.dds");
        assert!(dir.join("engine_block.dds").exists());
        assert!(!dir.join("0x11223344.dds").exists());

        // Manifest written and reloadable.
        let text = std::fs::read_to_string(&p.manifest).unwrap();
        let entries = def::parse(&text).unwrap();
        assert!(entries
            .iter()
            .any(|e| e.hash == 0x1122_3344 && e.path == "engine_block.dds"));

        let tpf = p.build(Some("proj")).unwrap();
        let defs = def::parse(&crate::tpf::read_def_text(&tpf).unwrap().unwrap()).unwrap();
        assert!(defs.iter().any(|d| d.path == "engine_block.dds"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_rejects_bad_names() {
        let dir = tmp("bad");
        std::fs::write(dir.join("0xAABBCCDD.dds"), vec![3u8; 8]).unwrap();
        let mut p = Project::open(&dir).unwrap();
        assert!(p.rename(0xAABB_CCDD, "").is_err());
        assert!(p.rename(0xAABB_CCDD, "a/b").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_extension_renames_and_keeps_manifest() {
        let dir = tmp("ext");
        std::fs::write(dir.join("0x11223344.dds"), vec![1u8; 16]).unwrap();
        let mut p = Project::open(&dir).unwrap();
        let new_rel = p.set_extension(0x1122_3344, ".png").unwrap();
        assert_eq!(new_rel, "0x11223344.png");
        assert!(dir.join("0x11223344.png").exists());
        assert!(!dir.join("0x11223344.dds").exists());
        let text = std::fs::read_to_string(&p.manifest).unwrap();
        assert!(def::parse(&text)
            .unwrap()
            .iter()
            .any(|e| e.hash == 0x1122_3344 && e.path == "0x11223344.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn convert_entry_reencodes_and_updates_manifest() {
        let dir = tmp("convert");
        let img = crate::convert::TextureImage::new(
            8,
            8,
            (0..64).flat_map(|i| [i as u8 * 4, 40, 80, 255]).collect(),
        )
        .unwrap();
        let png = crate::convert::encode_image(&img, "png").unwrap();
        std::fs::write(dir.join("car_0x11223344.png"), png).unwrap();

        let mut p = Project::open(&dir).unwrap();
        let converted = p
            .convert(
                0x1122_3344,
                "dds",
                crate::convert::DdsOptions {
                    codec: crate::texture::DdsCodec::Auto,
                    mipmaps: true,
                },
            )
            .unwrap();
        assert_eq!(converted.output_format, "DDS/DXT1");
        assert!(!dir.join("car_0x11223344.png").exists());
        let dds = std::fs::read(dir.join("car_0x11223344.dds")).unwrap();
        let info = crate::texture::parse_header(&dds).unwrap();
        assert_eq!(info.format, crate::texture::DdsFormat::Bc1);
        assert!(info.mip_count > 1);
        let text = std::fs::read_to_string(&p.manifest).unwrap();
        assert!(text.contains("0x11223344|car_0x11223344.dds"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_package_as_project() {
        let dir = tmp("import");
        let src = dir.join("mod.tpf");
        let entries = vec![
            crate::zip::ZipEntry::new("texmod.def", b"0x11223344|car.dds\n".to_vec()),
            crate::zip::ZipEntry::new("car.dds", vec![5u8; 32]),
        ];
        std::fs::write(
            &src,
            crate::tpf::write_entries(&entries, Some("imported")).unwrap(),
        )
        .unwrap();
        let out = dir.join("work");
        let p = import_package(&src, &out).unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].hash, 0x1122_3344);
        assert!(out.join("car.dds").is_file());
        assert_eq!(p.duplicate_hashes().len(), 0);
        assert!(p.missing_files().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_manifest_prefers_texmod_def() {
        let dir = tmp("manifest");
        std::fs::write(dir.join("other.log"), b"0x00000001|a.dds\n").unwrap();
        assert_eq!(find_manifest(&dir).unwrap(), dir.join("other.log"));
        std::fs::write(dir.join("texmod.def"), b"0x00000002|b.dds\n").unwrap();
        assert_eq!(find_manifest(&dir).unwrap(), dir.join("texmod.def"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
