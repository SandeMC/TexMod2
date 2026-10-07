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
}
