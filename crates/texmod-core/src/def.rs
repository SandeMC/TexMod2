//! The `.def` / `.log` definition format: `0xCHECKSUM|path/to/texture.ext`.
//!
//! A definition file maps a target texture hash to a replacement texture file.
//! The path may be absolute or relative to the definition file. Logging mode
//! appends lines in this exact format so a log file can be fed straight to Build
//! mode.

use crate::error::{Error, Result};
use crate::hash::{format_hash, parse_hash};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefEntry {
    pub hash: u32,
    pub path: String,
}

/// Parse a definition file's text.
///
/// Blank lines are skipped. Lines without a `|` separator are invalid. The
/// checksum is parsed as hex (optional `0x` prefix). Leading `./`, `.\`, `/`
/// and `\` are stripped from the path, matching uMod.
pub fn parse(text: &str) -> Result<Vec<DefEntry>> {
    // Definition files produced by TexMod are fixed-size buffers zero-padded
    // after the last line; drop NUL bytes before splitting.
    let cleaned = text.replace('\0', "");
    let mut out = Vec::new();
    for (lineno, raw) in cleaned.lines().enumerate() {
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            continue;
        }
        let (hash_part, path_part) = line.split_once('|').ok_or_else(|| {
            Error::Def(format!(
                "line {}: missing '|' separator: {line:?}",
                lineno + 1
            ))
        })?;
        let hash = parse_hash(hash_part).ok_or_else(|| {
            Error::Def(format!(
                "line {}: invalid checksum {:?}",
                lineno + 1,
                hash_part
            ))
        })?;
        let path = normalize_path(path_part.trim());
        if path.is_empty() {
            return Err(Error::Def(format!("line {}: empty path", lineno + 1)));
        }
        out.push(DefEntry { hash, path });
    }
    Ok(out)
}

/// Serialize entries back to the definition format (`0xHASH|path`).
pub fn serialize(entries: &[DefEntry]) -> String {
    let mut s = String::new();
    for e in entries {
        s.push_str(&format_hash(e.hash));
        s.push('|');
        s.push_str(&e.path);
        s.push('\n');
    }
    s
}

fn normalize_path(p: &str) -> String {
    let mut s = p.trim();
    loop {
        if let Some(rest) = s.strip_prefix("./") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix(".\\") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('/') {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('\\') {
            s = rest;
        } else {
            break;
        }
    }
    s.to_string()
}

impl DefEntry {
    /// Resolve this entry's path against the directory containing the def file.
    pub fn resolve(&self, def_dir: &Path) -> PathBuf {
        let p = Path::new(&self.path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            def_dir.join(p)
        }
    }

    /// Build an entry from an extracted texture filename of the form
    /// `GAMENAME.EXE_0xHASH.ext` (the hash is the part after the final `_`).
    pub fn hash_from_filename(file_name: &str) -> Option<u32> {
        let stem = file_name
            .rsplit_once('.')
            .map(|(a, _)| a)
            .unwrap_or(file_name);
        let tail = stem.rsplit_once('_').map(|(_, b)| b).unwrap_or(stem);
        // Require the canonical `0x` prefix so names like `marker_64.png` are
        // not mistaken for hash-bearing textures.
        if !(tail.starts_with("0x") || tail.starts_with("0X")) {
            return None;
        }
        parse_hash(tail)
    }
}

/// Scan `dir` (recursively) for texture files whose name carries a TexMod hash
/// (`NAME_0xHASH.ext` or `0xHASH.ext`) and return one entry per file with the
/// path relative to `dir` (forward slashes). This is the modern, def-free build
/// path: log textures, edit them in place (the filename keeps the hash), then
/// build a package straight from the folder. Definition/log/package files are
/// skipped. Duplicate hashes keep the lexicographically first path.
pub fn entries_from_dir(dir: &Path) -> Result<Vec<DefEntry>> {
    let mut out = scan_entries(dir)?;
    out.sort_by(|a, b| a.hash.cmp(&b.hash).then_with(|| a.path.cmp(&b.path)));
    out.dedup_by_key(|e| e.hash);
    Ok(out)
}

/// Every hash-named texture file in `dir` (recursive), *without* removing
/// duplicate hashes. Build uses this to warn about two files claiming the same
/// target texture (the first path wins).
pub fn scan_entries(dir: &Path) -> Result<Vec<DefEntry>> {
    let mut out = Vec::new();
    scan_dir(dir, dir, &mut out)?;
    out.sort_by(|a, b| a.hash.cmp(&b.hash).then_with(|| a.path.cmp(&b.path)));
    Ok(out)
}

/// Hashes claimed by more than one file in `dir`, with their relative paths.
pub fn duplicate_hash_files(dir: &Path) -> Result<Vec<(u32, Vec<String>)>> {
    let all = scan_entries(dir)?;
    let mut out: Vec<(u32, Vec<String>)> = Vec::new();
    for e in all {
        match out.last_mut() {
            Some((hash, paths)) if *hash == e.hash => paths.push(e.path),
            _ => out.push((e.hash, vec![e.path])),
        }
    }
    out.retain(|(_, paths)| paths.len() > 1);
    Ok(out)
}

fn scan_dir(root: &Path, dir: &Path, out: &mut Vec<DefEntry>) -> Result<()> {
    let rd = std::fs::read_dir(dir)
        .map_err(|e| Error::Def(format!("read dir '{}': {e}", dir.display())))?;
    for ent in rd {
        let ent = ent.map_err(|e| Error::Def(format!("read dir '{}': {e}", dir.display())))?;
        let path = ent.path();
        let is_dir = ent
            .file_type()
            .map_err(|e| Error::Def(format!("stat '{}': {e}", path.display())))?
            .is_dir();
        if is_dir {
            scan_dir(root, &path, out)?;
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(ext.as_str(), "def" | "log" | "tpf" | "txt" | "ini") {
            continue;
        }
        if !crate::convert::is_texture_ext(&ext) {
            continue;
        }
        if let Some(hash) = DefEntry::hash_from_filename(name) {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(DefEntry {
                hash,
                path: rel.to_string_lossy().replace('\\', "/"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let text = "0x487289A3|D:\\out\\MASSEFFECT3.EXE_0x487289A3.dds\n\
                    0x00ABCDEF|.\\rel\\tex.dds\n\
                    \n";
        let entries = parse(text).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].hash, 0x4872_89A3);
        assert_eq!(entries[0].path, "D:\\out\\MASSEFFECT3.EXE_0x487289A3.dds");
        assert_eq!(entries[1].hash, 0x00AB_CDEF);
        assert_eq!(entries[1].path, "rel\\tex.dds");
        let out = serialize(&entries);
        assert_eq!(parse(&out).unwrap(), entries);
    }

    #[test]
    fn hash_from_filename() {
        assert_eq!(
            DefEntry::hash_from_filename("SPEED2.EXE_0xFD11A16F.dds"),
            Some(0xFD11_A16F)
        );
        assert_eq!(DefEntry::hash_from_filename("store marker_64.tpf"), None);
    }

    #[test]
    fn reports_duplicate_hash_files() {
        let dir = std::env::temp_dir().join(format!("texmod2-dupdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a_0x11223344.dds"), b"a").unwrap();
        std::fs::write(dir.join("b_0x11223344.png"), b"b").unwrap();
        std::fs::write(dir.join("c_0x55667788.dds"), b"c").unwrap();
        let dups = duplicate_hash_files(&dir).unwrap();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].0, 0x1122_3344);
        assert_eq!(dups[0].1.len(), 2);
        assert_eq!(entries_from_dir(&dir).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_from_dir_scans_hash_names() {
        let dir = std::env::temp_dir().join(format!("texmod2-defdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("SPEED2.EXE_0xFD11A16F.dds"), b"a").unwrap();
        std::fs::write(dir.join("sub").join("0x00ABCDEF.png"), b"b").unwrap();
        std::fs::write(dir.join("notatexture.txt"), b"c").unwrap();
        std::fs::write(dir.join("texmod.def"), b"x").unwrap();

        let entries = entries_from_dir(&dir).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].hash, 0x00AB_CDEF);
        assert_eq!(entries[0].path, "sub/0x00ABCDEF.png");
        assert_eq!(entries[1].hash, 0xFD11_A16F);
        assert_eq!(entries[1].path, "SPEED2.EXE_0xFD11A16F.dds");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
