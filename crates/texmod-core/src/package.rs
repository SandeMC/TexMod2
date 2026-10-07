//! Package model shared by the CLI, host, and GUI.

use crate::def::DefEntry;
use crate::error::Result;
use crate::tpf;
use crate::zip::ZipEntry;
use std::path::{Path, PathBuf};

/// One replacement texture inside a package.
#[derive(Debug, Clone)]
pub struct PackageEntry {
    /// Hash of the *original* target texture that this data replaces.
    pub hash: u32,
    /// Archive entry name (also the def-relative path).
    pub name: String,
    /// Replacement texture bytes (usually a DDS).
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Package {
    pub source: Option<PathBuf>,
    pub comment: Option<String>,
    pub entries: Vec<PackageEntry>,
}

impl Package {
    pub fn from_tpf(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let mut pkg = Self::from_tpf_bytes(&bytes)?;
        pkg.source = Some(path.to_path_buf());
        Ok(pkg)
    }

    pub fn from_tpf_bytes(bytes: &[u8]) -> Result<Self> {
        let zentries = tpf::read_entries(bytes)?;
        let comment = tpf::read_comment(bytes);
        let mut entries = Vec::new();

        match tpf::def_from_entries(&zentries) {
            Some(defs) => {
                for d in defs? {
                    let want = tpf::normalize_entry_name(&d.path);
                    if let Some(z) = zentries
                        .iter()
                        .find(|z| tpf::normalize_entry_name(&z.name).eq_ignore_ascii_case(&want))
                    {
                        entries.push(PackageEntry {
                            hash: d.hash,
                            name: z.name.clone(),
                            data: z.data.clone(),
                        });
                    }
                }
            }
            None => {
                for z in &zentries {
                    if z.name.eq_ignore_ascii_case("texmod.def") {
                        continue;
                    }
                    if !z.name.to_ascii_lowercase().ends_with(".dds") {
                        continue;
                    }
                    if let Some(hash) = DefEntry::hash_from_filename(&z.name) {
                        entries.push(PackageEntry {
                            hash,
                            name: z.name.clone(),
                            data: z.data.clone(),
                        });
                    }
                }
            }
        }
        Ok(Package {
            source: None,
            comment,
            entries,
        })
    }

    /// Serialize this package to TPF bytes (a fresh `texmod.def` plus textures).
    pub fn to_tpf(&self) -> Result<Vec<u8>> {
        let mut zentries: Vec<ZipEntry> = Vec::new();
        let mut def_text = String::new();
        for e in &self.entries {
            def_text.push_str(&crate::hash::format_hash(e.hash));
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
