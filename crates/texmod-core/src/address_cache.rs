//! Persistent per-game texture-address index used by Chaos Mix. Only hashes and
//! dimensions are stored; texture bytes are never cached here.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

const SCHEMA: u32 = 1;
const MAX_ADDRESSES: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureAddress {
    pub hash: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStamp {
    pub len: u64,
    pub mtime: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddressCache {
    pub schema: u32,
    pub exe: String,
    pub build: BuildStamp,
    pub updated: u64,
    pub addresses: Vec<TextureAddress>,
}

#[derive(Debug, Clone)]
pub enum CacheStatus {
    Missing,
    Valid(AddressCache),
    /// Entries belong to another build of the game; ignore until refreshed.
    Stale(AddressCache),
    Corrupt,
}

/// Canonical comparison form for an executable path.
pub fn normalize_exe(path: &str) -> String {
    let trimmed = path.trim().trim_start_matches(r"\\?\");
    trimmed
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// FNV-1a 64-bit key of the normalized executable path.
pub fn game_key(exe: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in normalize_exe(exe).as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn safe_stem(exe: &str) -> String {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or("game").trim();
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("game");
    let mut out: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if out.is_empty() {
        out.push_str("game");
    }
    out
}

pub fn cache_path(data_dir: &Path, exe: &str) -> PathBuf {
    data_dir
        .join("address-cache")
        .join(format!("{}-{:016X}.json", safe_stem(exe), game_key(exe)))
}

fn unix_secs(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn build_stamp(exe_path: &Path) -> Option<BuildStamp> {
    let meta = std::fs::metadata(exe_path).ok()?;
    let mtime = meta.modified().ok().map(unix_secs).unwrap_or(0);
    Some(BuildStamp {
        len: meta.len(),
        mtime,
    })
}

pub fn load(data_dir: &Path, exe_path: &str) -> CacheStatus {
    let path = cache_path(data_dir, exe_path);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return CacheStatus::Missing;
    };
    let Ok(mut cache) = serde_json::from_str::<AddressCache>(&text) else {
        return CacheStatus::Corrupt;
    };
    if cache.schema != SCHEMA || normalize_exe(&cache.exe) != normalize_exe(exe_path) {
        return CacheStatus::Corrupt;
    }
    cache.addresses = sanitize(cache.addresses);
    if let Some(current) = build_stamp(Path::new(exe_path)) {
        if current != cache.build {
            return CacheStatus::Stale(cache);
        }
    }
    CacheStatus::Valid(cache)
}

fn sanitize(mut addresses: Vec<TextureAddress>) -> Vec<TextureAddress> {
    addresses.retain(|a| a.width > 0 && a.height > 0 && a.width <= 16384 && a.height <= 16384);
    addresses.sort_by_key(|a| a.hash);
    addresses.dedup_by_key(|a| a.hash);
    if addresses.len() > MAX_ADDRESSES {
        addresses.truncate(MAX_ADDRESSES);
    }
    addresses
}

/// Merge a run's discovered addresses into the per-game cache. Writes only
/// when the address set actually changed; returns `true` when a write happened.
pub fn record_run(
    data_dir: &Path,
    exe_path: &str,
    addresses: &[TextureAddress],
) -> io::Result<bool> {
    let incoming = sanitize(addresses.to_vec());
    if incoming.is_empty() {
        return Ok(false);
    }
    let path = cache_path(data_dir, exe_path);
    let previous = match load(data_dir, exe_path) {
        CacheStatus::Valid(c) => Some(c),
        _ => None,
    };
    let build = build_stamp(Path::new(exe_path)).unwrap_or(BuildStamp { len: 0, mtime: 0 });
    let mut merged = previous
        .as_ref()
        .map(|c| c.addresses.clone())
        .unwrap_or_default();
    let before = merged.clone();
    merged.extend(incoming);
    let merged = sanitize(merged);
    let unchanged = previous
        .as_ref()
        .is_some_and(|c| c.build == build && c.addresses == merged)
        || (previous.is_none() && merged == before);
    if unchanged {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let cache = AddressCache {
        schema: SCHEMA,
        exe: exe_path.to_string(),
        build,
        updated: unix_secs(std::time::SystemTime::now()),
        addresses: merged,
    };
    let text = serde_json::to_string(&cache).map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::copy(&tmp, &path);
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("texmod2-addr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn records_once_and_merges_new_addresses() {
        let dir = temp_dir("record");
        let exe = dir.join("Game.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let exe_s = exe.display().to_string();
        let a = TextureAddress {
            hash: 1,
            width: 64,
            height: 64,
            format: 21,
        };
        assert!(record_run(&dir, &exe_s, &[a]).unwrap());
        assert!(!record_run(&dir, &exe_s, &[a]).unwrap(), "no rewrite");
        let b = TextureAddress {
            hash: 2,
            width: 32,
            height: 16,
            format: 827611204,
        };
        assert!(record_run(&dir, &exe_s, &[a, b]).unwrap());
        match load(&dir, &exe_s) {
            CacheStatus::Valid(c) => {
                assert_eq!(c.addresses.len(), 2);
                assert!(c.addresses.iter().any(|x| x.hash == 2));
            }
            other => panic!("unexpected status: {other:?}"),
        }
        assert!(contains_no_texture_bytes(&cache_path(&dir, &exe_s)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn contains_no_texture_bytes(path: &Path) -> bool {
        let text = std::fs::read_to_string(path).unwrap();
        text.len() < 4096 && !text.contains("DDS ") && !text.contains("rgba")
    }

    #[test]
    fn stale_build_is_ignored_until_recorded() {
        let dir = temp_dir("stale");
        let exe = dir.join("Game.exe");
        std::fs::write(&exe, b"one").unwrap();
        let exe_s = exe.display().to_string();
        let a = TextureAddress {
            hash: 7,
            width: 16,
            height: 16,
            format: 21,
        };
        assert!(record_run(&dir, &exe_s, &[a]).unwrap());
        std::fs::write(&exe, b"a different size").unwrap();
        assert!(matches!(load(&dir, &exe_s), CacheStatus::Stale(_)));
        let b = TextureAddress {
            hash: 8,
            width: 32,
            height: 32,
            format: 21,
        };
        assert!(record_run(&dir, &exe_s, &[b]).unwrap());
        match load(&dir, &exe_s) {
            CacheStatus::Valid(c) => {
                assert_eq!(c.addresses.len(), 1);
                assert_eq!(c.addresses[0].hash, 8);
            }
            other => panic!("unexpected status: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalized_paths_share_a_key() {
        assert_eq!(
            game_key(r"C:\Games\Example\Game.exe"),
            game_key(r"\\?\c:/games/example/game.exe")
        );
    }
}
