//! Identify a game from its executable path, and find the executables that
//! belong to an installed game.
//!
//! Two jobs, both "best effort, never fail":
//!
//! * **Name** — a Steam app manifest's `name` is authoritative; otherwise the
//!   executable's own version resource (`ProductName` / `FileDescription`);
//!   otherwise the install folder, and only then the file name. This is what the
//!   GUI shows in the game library when the user points it at an `.exe`.
//! * **Icon** — Steam's cached capsule art is used when available, else the icon
//!   embedded in the executable is extracted (see [`crate::wininfo`]).
//!
//! For a Steam library entry we know the install folder but not which `.exe`
//! launches the game (manifests do not record it). [`find_executables`] walks the
//! folder once, skips the usual redistributable/installer noise, and ranks what
//! is left: 32-bit images first (both architectures are supported; a 32-bit
//! build is just the traditional pick), names that match the game title next,
//! launchers/settings tools last.

use std::path::{Path, PathBuf};

use crate::pe::{self, Bitness};
use crate::steam;

/// Where an identified display name came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameSource {
    /// A Steam app manifest (`appmanifest_<id>.acf`).
    Steam,
    /// The executable's version resource.
    VersionInfo,
    /// The install folder name.
    Folder,
    /// The executable file name.
    FileName,
}

impl NameSource {
    pub fn label(self) -> &'static str {
        match self {
            NameSource::Steam => "Steam",
            NameSource::VersionInfo => "version info",
            NameSource::Folder => "folder",
            NameSource::FileName => "file name",
        }
    }
}

/// A display name for a game executable, with its provenance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameIdentity {
    pub name: String,
    pub app_id: Option<u32>,
    pub source: NameSource,
}

/// An icon decoded to straight (non-premultiplied) RGBA.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The icon embedded in `exe`, rendered at roughly `size` pixels.
///
/// Returns `None` when the platform cannot read icons or the executable has
/// none; callers show a generated letter tile in that case.
pub fn executable_icon(exe: &Path, size: u32) -> Option<GameIcon> {
    #[cfg(windows)]
    {
        crate::wininfo::exe_icon(exe, size).map(|icon| GameIcon {
            width: icon.width,
            height: icon.height,
            rgba: icon.rgba,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, size);
        None
    }
}

/// Identify `exe`: Steam manifest name, then version resource, then path names.
pub fn identify(exe: &Path) -> GameIdentity {
    let app = steam::detect(exe);
    if let Some(app) = &app {
        if let Some(name) = steam::app_name(app.app_id) {
            return GameIdentity {
                name,
                app_id: Some(app.app_id),
                source: NameSource::Steam,
            };
        }
    }
    let app_id = app.as_ref().map(|a| a.app_id);
    if let Some(name) = version_title(exe) {
        return GameIdentity {
            name,
            app_id,
            source: NameSource::VersionInfo,
        };
    }
    if let Some(folder) = folder_title(exe) {
        return GameIdentity {
            name: folder,
            app_id,
            source: NameSource::Folder,
        };
    }
    let stem = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .map(prettify)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown game".to_string());
    GameIdentity {
        name: stem,
        app_id,
        source: NameSource::FileName,
    }
}

/// Product name / description from the executable's version resource.
fn version_title(exe: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        let strings = crate::wininfo::version_strings(exe);
        let get = |key: &str| {
            strings
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.clone())
        };
        let product = get("ProductName").filter(|p| !is_generic_product(p));
        let description = get("FileDescription").filter(|d| !is_generic_product(d));
        product
            .or(description)
            .map(|s| steam::clean_title(&s))
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        None
    }
}

#[cfg(windows)]
fn is_generic_product(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.is_empty() || lower == "game" || lower == "application" || lower == "launcher" {
        return true;
    }
    lower.contains("windows") && lower.contains("operating system")
        || lower.starts_with("microsoft visual c++")
        || lower.starts_with("microsoft .net")
        || lower.contains("setup")
}

/// A non-generic ancestor folder name (`Batman Arkham Origins` for
/// `.../Batman Arkham Origins/SinglePlayer/Binaries/Win32/BatmanOrigins.exe`).
pub fn folder_title(exe: &Path) -> Option<String> {
    let mut current = exe.parent();
    for _ in 0..4 {
        let dir = current?;
        let raw = dir.file_name()?.to_string_lossy();
        if !is_generic_dir(&raw) {
            let name = steam::clean_title(&prettify(&raw));
            if !name.is_empty() {
                return Some(name);
            }
        }
        current = dir.parent();
    }
    None
}

fn is_generic_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bin"
            | "bin32"
            | "bin64"
            | "binaries"
            | "win32"
            | "win64"
            | "x86"
            | "x64"
            | "amd64"
            | "game"
            | "system"
            | "release"
            | "retail"
            | "shipping"
            | "app"
            | "application"
            | "client"
            | "program"
            | "singleplayer"
            | "single-player"
            | "multiplayer"
            | "multi-player"
    )
}

/// Executable candidates found under a game folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Executable {
    pub path: PathBuf,
    pub bitness: Bitness,
    pub score: i32,
}

impl Executable {
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// Secondary list text, e.g. `32-bit (x86) · 12.4 MB`.
    pub fn summary(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            self.bitness.label().to_string()
        } else {
            format!("{} · {}", self.bitness.label(), human_size(size))
        }
    }
}

/// Rank executable candidates in `dir` for the game called `title`.
///
/// The first entry is the best guess; the list is capped at 24 so a game with a
/// hundred helper binaries does not flood the picker.
pub fn find_executables(dir: &Path, title: &str) -> Vec<Executable> {
    find_executables_preferred(dir, title, &[])
}

/// Like [`find_executables`], but ranks Steam's launch executables first.
pub fn find_executables_preferred(
    dir: &Path,
    title: &str,
    preferred: &[String],
) -> Vec<Executable> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let preferred: Vec<String> = preferred
        .iter()
        .map(|p| {
            p.rsplit(['\\', '/'])
                .next()
                .unwrap_or(p)
                .to_ascii_lowercase()
        })
        .collect();
    let mut files: Vec<(PathBuf, usize)> = Vec::new();
    let mut budget = 6_000usize;
    walk(dir, 0, &mut files, &mut budget);

    let target = normalize(title);
    let folder = folder_title(dir).map(|f| normalize(&f)).unwrap_or_default();
    let words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(|w| w.to_ascii_lowercase())
        .collect();

    let mut out: Vec<Executable> = Vec::new();
    for (path, depth) in files {
        let Some(score) = score_candidate(&path, depth, &target, &folder, &words, &preferred)
        else {
            continue;
        };
        out.push(Executable {
            bitness: pe::bitness_of(&path),
            path,
            score,
        });
    }
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.path.as_os_str().cmp(b.path.as_os_str()))
    });
    out.truncate(40);
    out
}

/// The single best executable for a game folder.
pub fn primary_executable(dir: &Path, title: &str) -> Option<PathBuf> {
    find_executables(dir, title)
        .into_iter()
        .next()
        .map(|e| e.path)
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, usize)>, budget: &mut usize) {
    const MAX_DEPTH: usize = 6;
    if depth > MAX_DEPTH || *budget == 0 || out.len() >= 200 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if file_type.is_dir() {
            if !name.starts_with('.') && !is_skip_dir(&name) {
                dirs.push(path);
            }
        } else if file_type.is_file()
            && name.to_ascii_lowercase().ends_with(".exe")
            && !is_skip_exe(&name)
        {
            out.push((path, depth));
        }
    }
    // Look in the folders that hold game binaries before huge asset trees, so
    // the budget is spent on candidates rather than on data files.
    dirs.sort_by_key(|p| dir_priority(p));
    for dir in dirs {
        if *budget == 0 || out.len() >= 200 {
            break;
        }
        walk(&dir, depth + 1, out, budget);
    }
}

fn dir_priority(path: &Path) -> u8 {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "bin" | "bin32" | "bin64" | "binaries" | "win32" | "win64" | "x86" | "x64" | "system"
        | "game" => 0,
        "content" | "data" | "assets" | "engine" => 2,
        _ => 1,
    }
}

fn is_skip_dir(name: &str) -> bool {
    const SKIP: &[&str] = &[
        "_commonredist",
        "redist",
        "redists",
        "redistributable",
        "redistributables",
        "directx",
        "vcredist",
        "dotnet",
        "installer",
        "__installer",
        "prerequisites",
        "support",
        "documentation",
        "manual",
        "manuals",
        "soundtrack",
        "soundtracks",
        "crashreport",
        "crashreports",
        "crashhandler",
        "easyanticheat",
        "anticheat",
        "eac",
        "battleye",
        "steamworks",
        "thirdparty",
        "backup",
        "backups",
    ];
    SKIP.contains(&name.to_ascii_lowercase().as_str())
}

fn is_skip_exe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    const EXACT: &[&str] = &[
        "unins000",
        "unins001",
        "uninstall",
        "setup",
        "install",
        "installer",
        "dxsetup",
        "dxwebsetup",
        "vcredist",
        "steamerrorreporter",
        "crashreporter",
        "crashhandler",
        "eula",
        "register",
        "activate",
    ];
    if EXACT
        .iter()
        .any(|s| stem == *s || stem.starts_with(&format!("{s}_")))
    {
        return true;
    }
    // Installers, anti-cheat/launcher helpers and crash reporters are never the
    // game, even when their name also contains the title or a 32-bit build.
    const JUNK: &[&str] = &[
        "easyanticheat",
        "anticheat",
        "eac_",
        "eac-",
        "eos_",
        "eos-",
        "subprocess",
        "crashreport",
        "crashhandler",
        "vcredist",
        "dxsetup",
        "dxwebsetup",
        "dotnetfx",
        "unins",
        "installer",
        "setup",
        "steamworks",
    ];
    JUNK.iter().any(|s| stem.contains(s))
}

/// `None` when the file is clearly not the game.
///
/// The game executable is normally one of the *largest* binaries and usually
/// carries the title in its name; a 32-bit build is only a tie-breaker (both
/// architectures are supported, but the biggest 64-bit game binary still beats
/// a 32-bit helper such as an anti-cheat installer).
fn score_candidate(
    path: &Path,
    depth: usize,
    target: &str,
    folder: &str,
    words: &[String],
    preferred: &[String],
) -> Option<i32> {
    let stem = path.file_stem()?.to_string_lossy();
    let stem_lower = stem.to_ascii_lowercase();
    let stem_norm = normalize(&stem);
    if stem_norm.is_empty() {
        return None;
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size > 0 && size < 16 * 1024 {
        return None;
    }

    let mut score = 8 - (depth as i32) * 2;
    // A game's launch stub normally sits next to its data folders, while the
    // `bin/` tree is full of SDK tools. Root-level candidates must stay visible
    // even when they are small (Source's hl2mp.exe/hl2mp_win64.exe are launchers).
    score += match depth {
        0 => 30,
        1 => 10,
        _ => 0,
    };
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if preferred.contains(&file_name) {
        // Steam's appinfo launch list is authoritative; put those executables at
        // the top even when the title does not resemble their file name.
        score += 240;
    }

    if !target.is_empty() {
        if stem_norm == target {
            score += 140;
        } else if stem_norm.len() >= 5
            && (target.contains(&stem_norm) || stem_norm.contains(target))
        {
            score += 55;
        }
        for word in words {
            if stem_lower.contains(word.as_str()) {
                score += 14;
            }
        }
    }
    if !folder.is_empty() && (stem_norm == folder || folder.contains(&stem_norm)) {
        score += 30;
    }

    // The real game binary is large; launchers and helpers are usually small.
    const MB: u64 = 1024 * 1024;
    score += match size {
        n if n >= 50 * MB => 50,
        n if n >= 10 * MB => 36,
        n if n >= 2 * MB => 20,
        n if n >= 512 * 1024 => 6,
        _ => -10,
    };

    let hay = format!(
        "{} {}",
        stem_lower,
        path.to_string_lossy().to_ascii_lowercase()
    );
    if hay.contains("\\bin\\") || hay.contains("\\binaries\\") {
        score += 6;
    }
    // Unreal's "shipping" binary is the actual game, not a helper.
    if stem_lower.contains("shipping") {
        score += 4;
    }
    for bad in [
        "launcher", "config", "settings", "updater", "service", "editor",
    ] {
        if hay.contains(bad) {
            score -= 15;
        }
    }
    if stem_lower.contains("server") || stem_lower.contains("dedicated") {
        score -= 8;
    }
    Some(score)
}

/// Split camel case and separators into a readable name.
fn prettify(raw: &str) -> String {
    let cleaned = raw.replace(['_', '.'], " ").replace('-', " ");
    let mut out = String::with_capacity(cleaned.len() + 8);
    let mut prev_lower = false;
    for c in cleaned.chars() {
        if c.is_uppercase() && prev_lower {
            out.push(' ');
        }
        out.push(c);
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lowercase alphanumerics only, for fuzzy title/name comparison.
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn human_size(n: u64) -> String {
    if n < 1024 * 1024 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_camel_case_names() {
        assert_eq!(prettify("BatmanOrigins"), "Batman Origins");
        assert_eq!(prettify("SPEED2"), "SPEED2");
        assert_eq!(prettify("nfs_underground2"), "nfs underground2");
    }

    #[test]
    fn prefers_a_real_folder_over_bin_directories() {
        let exe = Path::new(
            "C:/Games/Batman Arkham Origins/SinglePlayer/Binaries/Win32/BatmanOrigins.exe",
        );
        assert_eq!(folder_title(exe).as_deref(), Some("Batman Arkham Origins"));
        let flat = Path::new("C:/Games/My Game/MyGame.exe");
        assert_eq!(folder_title(flat).as_deref(), Some("My Game"));
    }

    #[test]
    fn falls_back_to_the_folder_name() {
        let exe = Path::new("C:/Games/My Game/bin/game.exe");
        let id = identify(exe);
        assert_eq!(id.name, "My Game");
        assert_eq!(id.source, NameSource::Folder);
        assert_eq!(id.app_id, None);
    }

    #[test]
    fn large_game_binary_beats_small_32_bit_helpers() {
        let dir = std::env::temp_dir().join(format!("texmod2-rank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The real game is the big 64-bit binary; the 32-bit ones are helpers.
        std::fs::write(
            dir.join("MCC-Win64-Shipping.exe"),
            fake_pe(0x8664, 12 * 1024 * 1024),
        )
        .unwrap();
        std::fs::write(
            dir.join("easyanticheat_eos_setup.exe"),
            fake_pe(0x014C, 900_000),
        )
        .unwrap();
        std::fs::write(dir.join("helper.exe"), fake_pe(0x014C, 1_000_000)).unwrap();

        let found = find_executables(&dir, "Halo: The Master Chief Collection");
        let names: Vec<String> = found.iter().map(|e| e.file_name()).collect();
        assert_eq!(
            names.first().map(String::as_str),
            Some("MCC-Win64-Shipping.exe"),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains("easyanticheat")),
            "{names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn reads_a_real_executables_version_resource() {
        let exe = Path::new(r"C:\Windows\System32\notepad.exe");
        if !exe.is_file() {
            return;
        }
        let id = identify(exe);
        assert_eq!(id.source, NameSource::VersionInfo, "{id:?}");
        assert!(!id.name.is_empty());
    }

    #[test]
    fn skips_installers_and_redistributables() {
        assert!(is_skip_exe("unins000.exe"));
        assert!(is_skip_exe("DXSETUP.exe"));
        assert!(!is_skip_exe("BatmanOrigins.exe"));
        assert!(is_skip_dir("_CommonRedist"));
        assert!(!is_skip_dir("Binaries"));
    }

    #[test]
    #[cfg(windows)]
    fn ranks_by_title_and_size_not_bitness() {
        let dir = std::env::temp_dir().join(format!("texmod2-exes-{}", std::process::id()));
        let nested = dir.join("Binaries").join("Win32");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(dir.join("_CommonRedist")).unwrap();
        // Minimal PE headers: x86 and x64.
        std::fs::write(dir.join("BatmanOrigins.exe"), fake_pe(0x014C, 2_000_000)).unwrap();
        std::fs::write(
            nested.join("BatmanOrigins-Win64-Shipping.exe"),
            fake_pe(0x8664, 2_000_000),
        )
        .unwrap();
        std::fs::write(dir.join("unins000.exe"), fake_pe(0x014C, 100_000)).unwrap();
        std::fs::write(dir.join("BatmanLauncher.exe"), fake_pe(0x014C, 900_000)).unwrap();
        std::fs::write(
            dir.join("_CommonRedist").join("vcredist_x86.exe"),
            fake_pe(0x014C, 5000),
        )
        .unwrap();

        let found = find_executables(&dir, "Batman: Arkham Origins");
        let names: Vec<String> = found.iter().map(|e| e.file_name()).collect();
        assert!(
            names
                .first()
                .is_some_and(|n| n.starts_with("BatmanOrigins")),
            "{names:?}"
        );
        assert!(
            names.get(1).is_some_and(|n| n.starts_with("BatmanOrigins")),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n == "unins000.exe"), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("vcredist")), "{names:?}");
        assert!(found.iter().all(|e| e.score > i32::MIN));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_small_root_launchers_visible() {
        let dir = std::env::temp_dir().join(format!("texmod2-hl2mp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("hl2mp.exe"), fake_pe(0x014C, 174_176)).unwrap();
        std::fs::write(dir.join("hl2mp_win64.exe"), fake_pe(0x8664, 190_048)).unwrap();
        std::fs::write(dir.join("bin/studiomdl.exe"), fake_pe(0x014C, 1_719_448)).unwrap();
        std::fs::write(dir.join("bin/vbsp.exe"), fake_pe(0x014C, 130_984)).unwrap();

        let found = find_executables(&dir, "Half-Life 2: Deathmatch");
        let names: Vec<String> = found.iter().map(|e| e.file_name()).collect();
        assert!(names.iter().any(|n| n == "hl2mp.exe"), "{names:?}");
        assert!(names.iter().any(|n| n == "hl2mp_win64.exe"), "{names:?}");

        let preferred = find_executables_preferred(
            &dir,
            "Half-Life 2: Deathmatch",
            &["hl2mp_win64.exe".to_string()],
        );
        assert_eq!(
            preferred.first().map(|e| e.file_name()).as_deref(),
            Some("hl2mp_win64.exe")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_the_test_executable_somehow() {
        let exe = std::env::current_exe().unwrap();
        let id = identify(&exe);
        assert!(!id.name.is_empty());
        assert!(matches!(
            id.source,
            NameSource::VersionInfo | NameSource::Folder | NameSource::FileName
        ));
    }

    fn fake_pe(machine: u16, size: usize) -> Vec<u8> {
        let mut b = vec![0u8; size];
        b[0] = b'M';
        b[1] = b'Z';
        b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        b[0x86..0x88].copy_from_slice(&0u16.to_le_bytes());
        b
    }
}
