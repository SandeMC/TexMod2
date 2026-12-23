//! Pure Windows <-> Linux path helpers for a Proton/Wine game talking to the
//! native Linux host.
//!
//! Wine exposes the Linux filesystem as drive `Z:` and the prefix as `C:`. The
//! backend reports Windows paths (`Z:\home\...\Game.exe`); the host records
//! Linux paths so `GameInfo`, process matching and the per-game address cache
//! all agree on one path.

use std::path::{Path, PathBuf};

/// Convert a Windows path to Linux. `Z:` maps to `/`; `C:` maps under
/// `drive_c` (the prefix's `drive_c` directory). Other drives and
/// drive-relative paths return `None`.
pub fn wine_to_linux(path: &str, drive_c: &Path) -> Option<PathBuf> {
    wine_to_linux_with(path, Some(drive_c))
}

/// Like [`wine_to_linux`], but `drive_c` may be absent. `Z:` paths need no
/// prefix; `C:` paths return `None` without one.
pub fn wine_to_linux_with(path: &str, drive_c: Option<&Path>) -> Option<PathBuf> {
    let trimmed = path.trim().trim_matches('"');
    let trimmed = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' {
        return None;
    }
    let drive = bytes[0].to_ascii_lowercase();
    let rest = &trimmed[2..];
    if !rest.is_empty() && !rest.starts_with('\\') && !rest.starts_with('/') {
        return None;
    }
    let rel = rest.trim_start_matches(['\\', '/']).replace('\\', "/");
    match drive {
        b'z' => {
            let mut out = PathBuf::from("/");
            if !rel.is_empty() {
                out.push(rel);
            }
            Some(out)
        }
        b'c' => {
            let mut out = drive_c?.to_path_buf();
            if !rel.is_empty() {
                out.push(rel);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Convert a Linux path to the Wine `Z:` path (Wine maps `/` to `Z:`).
pub fn linux_to_wine(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    if raw.starts_with('\\') {
        format!("Z:{raw}")
    } else {
        format!("Z:\\{raw}")
    }
}

/// The executable basename of a Windows or Linux path / command-line token.
pub fn windows_basename(path: &str) -> Option<&str> {
    let trimmed = path.trim().trim_matches('"');
    let leaf = trimmed.rsplit(['\\', '/']).next()?;
    (!leaf.is_empty()).then_some(leaf)
}

/// Best-effort Linux `drive_c` for a Windows `C:` path reported by `pid`.
///
/// Tries `TEXMOD2_WINEPREFIX`/`WINEPREFIX`, the process image (or its
/// `/proc/<pid>/exe` link) if it already lives inside a `drive_c`, and finally
/// the Steam `compatdata/*/pfx/drive_c` prefixes. Only needed for `C:`; `Z:`
/// paths translate without a prefix.
pub fn find_drive_c(pid: u32, win_path: &str) -> Option<PathBuf> {
    let trimmed = win_path.trim().trim_matches('"');
    let trimmed = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].eq_ignore_ascii_case(&b'c') {
        return None;
    }
    let rel = trimmed[2..]
        .trim_start_matches(['\\', '/'])
        .replace('\\', "/");
    if rel.is_empty() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["TEXMOD2_WINEPREFIX", "WINEPREFIX"] {
        if let Some(prefix) = std::env::var_os(var) {
            let dc = PathBuf::from(prefix).join("drive_c");
            if dc.is_dir() {
                candidates.push(dc);
            }
        }
    }
    if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(dc) = drive_c_of_path(&exe) {
            candidates.push(dc);
        }
    }
    for library in crate::steam::libraries() {
        let compat = library.join("steamapps").join("compatdata");
        if let Ok(entries) = std::fs::read_dir(&compat) {
            for entry in entries.flatten() {
                let dc = entry.path().join("pfx").join("drive_c");
                if dc.is_dir() {
                    candidates.push(dc);
                }
            }
        }
    }
    candidates
        .iter()
        .find(|dc| dc.join(&rel).exists())
        .cloned()
        .or_else(|| (candidates.len() == 1).then(|| candidates[0].clone()))
}

/// The `drive_c` directory containing `path`, if any.
fn drive_c_of_path(path: &Path) -> Option<PathBuf> {
    let mut current = Some(path);
    while let Some(p) = current {
        if p.file_name().is_some_and(|n| n == "drive_c") {
            return Some(p.to_path_buf());
        }
        current = p.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z_drive_maps_to_root() {
        let drive_c = Path::new("/home/u/.steam/steam/steamapps/compatdata/123/pfx/drive_c");
        assert_eq!(
            wine_to_linux(r"Z:\home\u\Games\Game.exe", drive_c),
            Some(PathBuf::from("/home/u/Games/Game.exe"))
        );
        assert_eq!(
            wine_to_linux("z:/home/u/Games/Game.exe", drive_c),
            Some(PathBuf::from("/home/u/Games/Game.exe"))
        );
        assert_eq!(
            wine_to_linux(r"\\?\Z:\home\u\Game.exe", drive_c),
            Some(PathBuf::from("/home/u/Game.exe"))
        );
    }

    #[test]
    fn c_drive_maps_under_drive_c() {
        let drive_c = Path::new("/prefix/drive_c");
        assert_eq!(
            wine_to_linux(r"C:\Games\Demo\Game.exe", drive_c),
            Some(PathBuf::from("/prefix/drive_c/Games/Demo/Game.exe"))
        );
        assert_eq!(
            wine_to_linux("c:/Games/Demo/Game.exe", drive_c),
            Some(PathBuf::from("/prefix/drive_c/Games/Demo/Game.exe"))
        );
        assert_eq!(wine_to_linux_with(r"C:\Games\Demo\Game.exe", None), None);
        assert_eq!(wine_to_linux(r"D:\Games\Demo\Game.exe", drive_c), None);
        assert_eq!(wine_to_linux(r"C:Games\Demo", drive_c), None);
        assert_eq!(wine_to_linux("relative/path", drive_c), None);
    }

    #[test]
    fn linux_paths_become_z_drive_paths() {
        assert_eq!(
            linux_to_wine(Path::new("/home/u/Games/Game.exe")),
            r"Z:\home\u\Games\Game.exe"
        );
        assert_eq!(linux_to_wine(Path::new("/")), r"Z:\");
    }

    #[test]
    fn paths_round_trip_through_z() {
        let linux = Path::new("/home/u/Games/Game.exe");
        let windows = linux_to_wine(linux);
        assert_eq!(
            wine_to_linux(&windows, Path::new("/unused")),
            Some(linux.to_path_buf())
        );
    }

    #[test]
    fn extracts_windows_and_linux_basenames() {
        assert_eq!(windows_basename(r"Z:\home\u\Game.exe"), Some("Game.exe"));
        assert_eq!(windows_basename("/home/u/Game.exe"), Some("Game.exe"));
        assert_eq!(
            windows_basename("\"C:\\Games\\Game.exe\""),
            Some("Game.exe")
        );
        assert_eq!(windows_basename(""), None);
    }
}
