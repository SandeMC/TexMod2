//! Steam discovery: installed libraries, installed apps (their names and
//! artwork), and launching a game through Steam.
//!
//! Some titles (Steam DRM, launcher hand-offs) only start correctly when Steam
//! creates the process. TexMod2 cannot pre-inject in that case, so Steam launches
//! pair with file-based delivery (ASI or the drop-in proxy) and the caller waits
//! for the game process by image name (see [`crate::process`]).
//!
//! The library scan powers the GUI's "Steam library" picker: every
//! `steamapps/appmanifest_<id>.acf` gives the app id, display name, install
//! folder and last-played time, and the client's `appcache/librarycache` holds
//! the capsule art. Only what is on disk is reported; Steam itself is never
//! required to be running.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// A Steam install that owns the selected game executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamApp {
    /// Steam App ID (the number in `appmanifest_<id>.acf`).
    pub app_id: u32,
    /// `steam.exe` of the library that owns the game (Windows), or the
    /// launcher command/program on Linux.
    pub steam_exe: PathBuf,
    /// Library root (the folder that contains `steamapps`).
    pub library: PathBuf,
    /// Command prefix (program + leading arguments) used to launch. Empty means
    /// just `steam_exe`; on Linux this may be
    /// `flatpak run com.valvesoftware.Steam` or a `steam` script.
    pub launch_prefix: Vec<String>,
}

impl SteamApp {
    pub fn describe(&self) -> String {
        format!("Steam app {} ({})", self.app_id, self.steam_exe.display())
    }

    /// Directory Steam uses for this app's compat data (Wine/Proton prefix and
    /// config).
    pub fn compat_data_dir(&self) -> PathBuf {
        self.library
            .join("steamapps")
            .join("compatdata")
            .join(self.app_id.to_string())
    }

    /// Proton/Wine prefix `<library>/steamapps/compatdata/<appid>/pfx` when it
    /// exists.
    pub fn prefix(&self) -> Option<PathBuf> {
        let pfx = self.compat_data_dir().join("pfx");
        pfx.is_dir().then_some(pfx)
    }

    /// Path to the app's Proton config when present: the compatdata
    /// `config_info`/`version` file, or the Steam `config.vdf` that maps this
    /// app to a Proton tool.
    pub fn proton_config(&self) -> Option<PathBuf> {
        let compat = self.compat_data_dir();
        for name in ["config_info", "version"] {
            let path = compat.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
        for root in steam_roots() {
            let path = root.join("config").join("config.vdf");
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if config_mentions_compat_tool(&text, self.app_id) {
                return Some(path);
            }
        }
        None
    }

    /// Whether Steam has a Proton prefix or Proton config for this app.
    pub fn uses_proton(&self) -> bool {
        self.prefix().is_some() || self.proton_config().is_some()
    }

    /// Command prefix (program + leading arguments) used by [`launch`],
    /// including a `TEXMOD2_STEAM_CMD` override.
    pub fn launch_command(&self) -> Vec<String> {
        launch_tokens(self)
    }
}

/// An installed Steam app, as described by its `appmanifest_<id>.acf`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamGame {
    pub app_id: u32,
    /// Display name from the manifest (what the Steam client shows).
    pub name: String,
    /// `<library>/steamapps/common/<installdir>`.
    pub install_dir: PathBuf,
    /// Library root (the folder that contains `steamapps`).
    pub library: PathBuf,
    /// `LastPlayed` (unix seconds, 0 when never played).
    pub last_played: u64,
    /// `SizeOnDisk` in bytes (0 when the manifest does not say).
    pub size_on_disk: u64,
}

impl SteamGame {
    /// Capsule artwork for this app, when the client left it in its cache.
    pub fn header_image(&self) -> Option<PathBuf> {
        header_image(self.app_id)
    }
}

/// Executables Steam's `appinfo.vdf` lists as launch targets for `app_id`.
///
/// Steam's per-library `appmanifest_<id>.acf` only stores the install directory
/// (and `steam.exe` as `LauncherPath`), not the game's default executable. The
/// launch list lives in the client-wide `appcache/appinfo.vdf`; this reads the
/// app record and returns the `.exe` values it contains, most useful first.
pub fn launch_executables(app_id: u32) -> Vec<String> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u32, Vec<String>>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some(v) = map.get(&app_id) {
            return v.clone();
        }
    }
    let mut found = Vec::new();
    for root in steam_roots() {
        let path = root.join("appcache").join("appinfo.vdf");
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        found = app_executables_from_appinfo(&bytes, app_id);
        if !found.is_empty() {
            break;
        }
    }
    if let Ok(mut map) = cache.lock() {
        map.insert(app_id, found.clone());
    }
    found
}

fn u32_at(bytes: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *bytes.get(o)?,
        *bytes.get(o + 1)?,
        *bytes.get(o + 2)?,
        *bytes.get(o + 3)?,
    ]))
}

/// Extract `.exe` strings from the `appinfo.vdf` record for `app_id`.
///
/// The v29 file interleaves fixed record fields with a binary VDF block. Parsing
/// the whole block is unnecessary for this purpose: the record's size is stored
/// in its header, so we locate a header whose app id/size/state are plausible and
/// scan only that record's bytes for executable names.
fn app_executables_from_appinfo(bytes: &[u8], app_id: u32) -> Vec<String> {
    if bytes.len() < 32 {
        return Vec::new();
    }
    let mut best: Option<(usize, usize, bool)> = None;
    for o in 16..bytes.len().saturating_sub(32) {
        if u32_at(bytes, o) != Some(app_id) {
            continue;
        }
        let Some(size) = u32_at(bytes, o + 4).map(|v| v as usize) else {
            continue;
        };
        let Some(state) = u32_at(bytes, o + 8) else {
            continue;
        };
        if !(64..=32 * 1024 * 1024).contains(&size)
            || !(1..=5).contains(&state)
            || o + size > bytes.len()
        {
            continue;
        }
        let next_ok = match (u32_at(bytes, o + size), u32_at(bytes, o + size + 4)) {
            (Some(next_id), Some(next_size)) => {
                next_id < 10_000_000 && (64..=32 * 1024 * 1024).contains(&(next_size as usize))
            }
            _ => true,
        };
        let better = best.map_or(true, |(_, bs, bok)| {
            (next_ok && !bok) || (next_ok == bok && size > bs)
        });
        if better {
            best = Some((o, size, next_ok));
        }
    }
    let Some((start, size, _)) = best else {
        return Vec::new();
    };
    let record = &bytes[start..start + size];
    let mut out: Vec<String> = Vec::new();
    let mut run = String::new();
    for &b in record {
        if (0x20..=0x7E).contains(&b) {
            run.push(b as char);
            continue;
        }
        take_exe(&run, &mut out);
        run.clear();
    }
    take_exe(&run, &mut out);
    out
}

fn take_exe(run: &str, out: &mut Vec<String>) {
    let trimmed = run.trim();
    if !trimmed.to_ascii_lowercase().ends_with(".exe") {
        return;
    }
    let name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string();
    if name.is_empty()
        || name.eq_ignore_ascii_case("steam.exe")
        || name.eq_ignore_ascii_case("steamerrorreporter.exe")
        || out.iter().any(|n| n.eq_ignore_ascii_case(&name))
    {
        return;
    }
    out.push(name);
}

/// Find the App ID and `steam.exe` for `exe`:
///
/// 1. `steam_appid.txt` next to the executable (shipped by many games);
/// 2. the library's `steamapps/appmanifest_<id>.acf` whose `installdir` is the
///    folder under `steamapps/common` that contains the executable.
pub fn detect(exe: &Path) -> Option<SteamApp> {
    let install_dir = install_dir(exe)?;
    // <library>\steamapps\common\<installdir> -> <library>
    let library = install_dir.parent()?.parent()?.parent()?.to_path_buf();
    let explicit = appid_txt(exe);
    let app_id = match explicit {
        Some(id) => id,
        None => app_id_from_manifests(&library.join("steamapps"), install_dir.file_name()?)?,
    };
    #[cfg(windows)]
    let (steam_exe, launch_prefix) = {
        let steam_exe = find_steam_exe(&library)?;
        (steam_exe, Vec::new())
    };
    #[cfg(not(windows))]
    let (steam_exe, launch_prefix) = {
        let launch_prefix = linux_launch_prefix(&library);
        let steam_exe = launch_prefix
            .first()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("steam"));
        (steam_exe, launch_prefix)
    };
    Some(SteamApp {
        app_id,
        steam_exe,
        library,
        launch_prefix,
    })
}

/// `<library>\steamapps\common\<installdir>` containing `exe`.
fn install_dir(exe: &Path) -> Option<PathBuf> {
    let steamapps = exe.ancestors().find(|a| {
        a.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
    })?;
    let common = steamapps.join("common");
    let rest = exe.strip_prefix(&common).ok()?;
    let name = rest.components().next()?;
    Some(common.join(name))
}

fn appid_txt(exe: &Path) -> Option<u32> {
    let path = exe.parent()?.join("steam_appid.txt");
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(windows)]
fn find_steam_exe(library: &Path) -> Option<PathBuf> {
    let mut candidates = vec![library.join("steam.exe")];
    candidates.extend(steam_roots().into_iter().map(|r| r.join("steam.exe")));
    candidates.into_iter().find(|p| p.is_file())
}

/// Launch command prefix for Steam on Linux. Respects `steam.sh`/`steam`
/// scripts, a Flatpak deployment, and falls back to `steam` on `PATH`.
#[cfg(not(windows))]
fn linux_launch_prefix(library: &Path) -> Vec<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let flatpak_root = home
        .as_ref()
        .map(|h| h.join(".var").join("app").join("com.valvesoftware.Steam"));
    if flatpak_root
        .as_ref()
        .is_some_and(|r| library.starts_with(r))
    {
        return vec![
            "flatpak".into(),
            "run".into(),
            "com.valvesoftware.Steam".into(),
        ];
    }
    let mut candidates = vec![
        library.join("steam.sh"),
        library.join("steam"),
        library.join("steam.exe"),
    ];
    for root in steam_roots() {
        candidates.push(root.join("steam.sh"));
        candidates.push(root.join("steam"));
    }
    candidates.push(PathBuf::from("/usr/bin/steam"));
    candidates.push(PathBuf::from("/usr/games/steam"));
    if let Some(path) = candidates.into_iter().find(|p| p.is_file()) {
        return vec![path.to_string_lossy().into_owned()];
    }
    if flatpak_root.is_some_and(|r| r.is_dir()) {
        return vec![
            "flatpak".into(),
            "run".into(),
            "com.valvesoftware.Steam".into(),
        ];
    }
    vec!["steam".into()]
}

fn app_id_from_manifests(steamapps: &Path, install_name: &std::ffi::OsStr) -> Option<u32> {
    let want = install_name.to_string_lossy();
    for entry in std::fs::read_dir(steamapps).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(id) = name
            .strip_prefix("appmanifest_")
            .and_then(|s| s.strip_suffix(".acf"))
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if installdir(&text).is_some_and(|d| d.eq_ignore_ascii_case(&want)) {
            if let Ok(id) = id.parse() {
                return Some(id);
            }
        }
    }
    None
}

/// Value of `"installdir"` in an ACF file.
fn installdir(text: &str) -> Option<String> {
    vdf_value(text, "installdir")
}

// ---------------------------------------------------------------------------
// Library discovery
// ---------------------------------------------------------------------------

/// Every Steam installation root found on this machine.
///
/// The registry is the reliable source (Steam can live anywhere); the usual
/// install folders are added as a fallback for portable setups.
pub fn steam_roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(p) = registry_steam_path() {
        out.push(p);
    }
    #[cfg(windows)]
    {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(var) {
                out.push(PathBuf::from(dir).join("Steam"));
            }
        }
        out.push(PathBuf::from(r"C:\Steam"));
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            out.extend(linux_steam_roots_from_home(Path::new(&home)));
        }
    }
    dedupe(out.into_iter().filter(|p| p.join("steamapps").is_dir()))
}

#[cfg(not(windows))]
fn linux_steam_roots_from_home(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".steam").join("steam"),
        home.join(".steam").join("root"),
        home.join(".local").join("share").join("Steam"),
        home.join(".var")
            .join("app")
            .join("com.valvesoftware.Steam")
            .join(".local")
            .join("share")
            .join("Steam"),
    ]
}

/// Whether Steam's `config.vdf` maps `app_id` to a Proton compatibility tool.
fn config_mentions_compat_tool(text: &str, app_id: u32) -> bool {
    let tokens = vdf_tokens(text);
    let want = app_id.to_string();
    tokens.iter().enumerate().any(|(i, token)| {
        token == &want
            && tokens[i + 1..(i + 8).min(tokens.len())]
                .iter()
                .any(|value| value.to_ascii_lowercase().contains("proton"))
    })
}

/// Every library root: the Steam installs themselves plus every extra library
/// listed in their `steamapps/libraryfolders.vdf`.
pub fn libraries() -> Vec<PathBuf> {
    let roots = steam_roots();
    let mut out = roots.clone();
    for root in &roots {
        for extra in library_folders(root) {
            if extra.join("steamapps").is_dir() {
                out.push(extra);
            }
        }
    }
    dedupe(out)
}

/// Extra library roots from `<root>/steamapps/libraryfolders.vdf`.
fn library_folders(root: &Path) -> Vec<PathBuf> {
    let candidates = [
        root.join("steamapps").join("libraryfolders.vdf"),
        root.join("config").join("libraryfolders.vdf"),
    ];
    let Some(text) = candidates
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
    else {
        return Vec::new();
    };
    library_folder_paths(&text)
}

/// Paths in a `libraryfolders.vdf`, covering both the current `"path" "…"` form
/// and the legacy `"1" "…"` form.
fn library_folder_paths(text: &str) -> Vec<PathBuf> {
    let tokens = vdf_tokens(text);
    let mut out = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let is_value_of_path_key = i > 0 && tokens[i - 1].eq_ignore_ascii_case("path");
        if is_value_of_path_key {
            if token.contains('\\') || token.contains('/') {
                out.push(PathBuf::from(token));
            }
            continue;
        }
        if token.eq_ignore_ascii_case("path") {
            // Its value is handled on the next iteration.
            continue;
        }
        // Legacy form: `"1" "E:\\Games\\Steam"`.
        let bytes = token.as_bytes();
        let looks_like_path = (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
            || token.starts_with('/');
        if looks_like_path {
            out.push(PathBuf::from(token));
        }
    }
    dedupe(out)
}

/// All installed apps across every library, de-duplicated and sorted by name.
pub fn installed_games() -> Vec<SteamGame> {
    let mut out: Vec<SteamGame> = Vec::new();
    for library in libraries() {
        out.extend(games_in_library(&library));
    }
    out.sort_by_key(|g| g.name.to_lowercase());
    out.dedup_by_key(|g| g.app_id);
    out
}

/// Installed apps in one library (unreadable manifests are skipped).
pub fn games_in_library(library: &Path) -> Vec<SteamGame> {
    let steamapps = library.join("steamapps");
    let Ok(dir) = std::fs::read_dir(&steamapps) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let file = entry.file_name().to_string_lossy().to_string();
        let Some(id) = file
            .strip_prefix("appmanifest_")
            .and_then(|s| s.strip_suffix(".acf"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(name) = vdf_value(&text, "name").filter(|n| !is_tool(n, id)) else {
            continue;
        };
        let Some(folder) = vdf_value(&text, "installdir") else {
            continue;
        };
        let install_dir = steamapps.join("common").join(folder);
        if !install_dir.is_dir() {
            continue;
        }
        out.push(SteamGame {
            app_id: id,
            name: clean_title(&name),
            install_dir,
            library: library.to_path_buf(),
            last_played: vdf_value(&text, "LastPlayed")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            size_on_disk: vdf_value(&text, "SizeOnDisk")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        });
    }
    out
}

/// Display name for an installed app id (scans the manifests).
pub fn app_name(app_id: u32) -> Option<String> {
    for library in libraries() {
        let path = library
            .join("steamapps")
            .join(format!("appmanifest_{app_id}.acf"));
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Some(name) = vdf_value(&text, "name") {
            return Some(clean_title(&name));
        }
    }
    None
}

/// Capsule artwork (`460x215` header) Steam cached for `app_id`, if present.
pub fn header_image(app_id: u32) -> Option<PathBuf> {
    steam_roots()
        .iter()
        .find_map(|root| header_image_in_root(root, app_id))
}

/// Artwork in one Steam root's client cache.
fn header_image_in_root(root: &Path, app_id: u32) -> Option<PathBuf> {
    let cache = root.join("appcache").join("librarycache");
    let dir = cache.join(app_id.to_string());
    for name in [
        "header.jpg",
        "library_header.jpg",
        "library_hero.jpg",
        "library_600x900.jpg",
        "logo.png",
    ] {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    for name in [
        format!("{app_id}_header.jpg"),
        format!("{app_id}.jpg"),
        format!("{app_id}_logo.png"),
    ] {
        // Legacy flat layout: <cache>/<appid>_header.jpg and friends.
        let path = cache.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn is_tool(name: &str, app_id: u32) -> bool {
    const TOOL_IDS: [u32; 6] = [228980, 1070560, 1391110, 1628350, 1493710, 250820];
    if TOOL_IDS.contains(&app_id) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    [
        "steamworks common redistributables",
        "steam linux runtime",
        "proton",
        "steamvr",
        "steam audio",
    ]
    .iter()
    .any(|t| lower.contains(t))
}

// ---------------------------------------------------------------------------
// VDF helpers
// ---------------------------------------------------------------------------

/// All quoted strings in a VDF/ACF file, unescaped, in order.
pub(crate) fn vdf_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut token = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => token.push('\n'),
                    Some('t') => token.push('\t'),
                    Some(other) => token.push(other),
                    None => break,
                },
                _ => token.push(c),
            }
        }
        out.push(token);
    }
    out
}

/// The value that follows `key` in a VDF/ACF file.
pub(crate) fn vdf_value(text: &str, key: &str) -> Option<String> {
    let tokens = vdf_tokens(text);
    tokens
        .windows(2)
        .find(|w| w[0].eq_ignore_ascii_case(key))
        .map(|w| w[1].clone())
}

/// Drop trademark signs, collapse whitespace.
pub(crate) fn clean_title(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !matches!(c, '\u{2122}' | '\u{00ae}' | '\u{00a9}'))
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn dedupe(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen = Vec::new();
    for path in paths {
        let key = path.to_string_lossy().to_ascii_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(path);
    }
    out
}

#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::ptr::null_mut;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: *mut c_void,
            sub_key: *const u16,
            options: u32,
            access: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn RegQueryValueExW(
            key: *mut c_void,
            value: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }

    const HKEY_CURRENT_USER: *mut c_void = 0x8000_0001usize as *mut c_void;
    const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002usize as *mut c_void;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query(root: *mut c_void, sub_key: &str, value: &str) -> Option<PathBuf> {
        let mut key: *mut c_void = null_mut();
        let sub = wide(sub_key);
        let rc = unsafe { RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ, &mut key) };
        if rc != 0 || key.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let mut kind = 0u32;
        let name = wide(value);
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                null_mut(),
                &mut kind,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
            )
        };
        unsafe { RegCloseKey(key) };
        if rc != 0 || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
            return None;
        }
        let units = (len as usize / 2).min(buf.len());
        let text = OsString::from_wide(&buf[..units]);
        let text = text.to_string_lossy();
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    query(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
        .or_else(|| {
            query(
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Valve\Steam",
                "InstallPath",
            )
        })
        .or_else(|| query(HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"))
}

#[cfg(not(windows))]
fn registry_steam_path() -> Option<PathBuf> {
    None
}

/// Start `app` through Steam, forwarding `args` as launch options.
pub fn launch(app: &SteamApp, args: &[OsString]) -> io::Result<Child> {
    steam_command(app, args).spawn()
}

/// Command prefix used by [`steam_command`], honoring `TEXMOD2_STEAM_CMD`.
fn launch_tokens(app: &SteamApp) -> Vec<String> {
    let override_cmd = std::env::var("TEXMOD2_STEAM_CMD").ok();
    launch_tokens_with(app, override_cmd.as_deref())
}

fn launch_tokens_with(app: &SteamApp, override_cmd: Option<&str>) -> Vec<String> {
    if let Some(cmd) = override_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        if Path::new(cmd).is_file() {
            return vec![cmd.to_string()];
        }
        let tokens = split_command(cmd);
        if !tokens.is_empty() {
            return tokens;
        }
    }
    if app.launch_prefix.is_empty() {
        vec![app.steam_exe.to_string_lossy().into_owned()]
    } else {
        app.launch_prefix.clone()
    }
}

/// Split a command string into tokens, honoring single/double quotes.
fn split_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for ch in cmd.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                started = true;
            }
            None if ch.is_whitespace() => {
                if started || !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started || !current.is_empty() {
        out.push(current);
    }
    out
}

/// `steam.exe -applaunch <appid> <args...>` (or the Linux/Flatpak equivalent) —
/// the CLI form that keeps Steam as the parent process (required by Steam DRM)
/// while still forwarding game options.
fn steam_command(app: &SteamApp, args: &[OsString]) -> Command {
    let tokens = launch_tokens(app);
    let mut cmd = Command::new(
        tokens
            .first()
            .map(String::as_str)
            .unwrap_or_else(|| app.steam_exe.to_str().unwrap_or("steam")),
    );
    cmd.args(tokens.iter().skip(1));
    cmd.arg("-applaunch").arg(app.app_id.to_string());
    cmd.args(args);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_launch_executables_from_an_appinfo_record() {
        let size = 160usize;
        let mut b = vec![0u8; 16];
        b.extend_from_slice(&320u32.to_le_bytes());
        b.extend_from_slice(&(size as u32).to_le_bytes());
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&0x6A8C_A3D1u32.to_le_bytes());
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(b"hl2mp.exe\0launch\0hl2mp_win64.exe\0");
        b.resize(16 + size, 0);
        // The record boundary makes the size/state check decisive.
        b.extend_from_slice(&340u32.to_le_bytes());
        b.extend_from_slice(&128u32.to_le_bytes());
        let exes = app_executables_from_appinfo(&b, 320);
        assert!(exes.iter().any(|e| e == "hl2mp.exe"), "{exes:?}");
        assert!(exes.iter().any(|e| e == "hl2mp_win64.exe"), "{exes:?}");
    }

    /// Opt-in sanity check against the machine's real Steam cache (skipped when
    /// Steam is not installed).
    #[test]
    fn finds_real_hl2dm_launch_executables_when_available() {
        for root in steam_roots() {
            let path = root.join("appcache").join("appinfo.vdf");
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let exes = app_executables_from_appinfo(&bytes, 320);
            if exes.is_empty() {
                continue;
            }
            assert!(
                exes.iter().any(|e| e.eq_ignore_ascii_case("hl2mp.exe")),
                "{exes:?}"
            );
            assert!(
                exes.iter()
                    .any(|e| e.eq_ignore_ascii_case("hl2mp_win64.exe")),
                "{exes:?}"
            );
            return;
        }
    }

    #[test]
    fn reads_installdir_from_acf() {
        let acf = r#"
"AppState"
{
	"appid"		"209000"
	"name"		"Batman: Arkham Origins"
	"installdir"		"Batman Arkham Origins"
	"StateFlags"		"4"
}"#;
        assert_eq!(installdir(acf).as_deref(), Some("Batman Arkham Origins"));
        assert_eq!(installdir("no manifest here"), None);
        assert_eq!(
            vdf_value(acf, "name").as_deref(),
            Some("Batman: Arkham Origins")
        );
    }

    #[test]
    fn finds_the_library_layout() {
        let exe = Path::new(
            "E:/Games/Steam/SteamApps/common/Batman Arkham Origins/SinglePlayer/Binaries/Win32/BatmanOrigins.exe",
        );
        let dir = install_dir(exe).expect("installdir");
        assert_eq!(
            dir,
            PathBuf::from("E:/Games/Steam/SteamApps/common/Batman Arkham Origins")
        );
        let library = dir.parent().unwrap().parent().unwrap().parent().unwrap();
        assert_eq!(library.file_name().unwrap(), "Steam");
        assert!(install_dir(Path::new("C:/Games/foo/bar.exe")).is_none());
    }

    #[test]
    fn reads_both_libraryfolders_forms() {
        let modern = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"contentid"		"123"
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
	}
}"#;
        assert_eq!(
            library_folder_paths(modern),
            [
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
            ]
        );
        let legacy = r#"
"LibraryFolders"
{
	"TimeNextStatsReport"		"1234567890"
	"ContentStatsID"		"-42"
	"1"		"E:\\Games\\Steam"
}"#;
        assert_eq!(
            library_folder_paths(legacy),
            [PathBuf::from(r"E:\Games\Steam")]
        );
    }

    #[test]
    fn reads_names_played_time_and_skips_tools() {
        let dir = std::env::temp_dir().join(format!("texmod2-steam-{}", std::process::id()));
        let steamapps = dir.join("steamapps");
        let common = steamapps.join("common");
        let game_dir = common.join("Batman Arkham Origins");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_209000.acf"),
            r#""AppState"
{
	"appid"		"209000"
	"name"		"Batman™: Arkham Origins"
	"installdir"		"Batman Arkham Origins"
	"LastPlayed"		"1700000000"
	"SizeOnDisk"		"12345"
}"#,
        )
        .unwrap();
        std::fs::write(
            steamapps.join("appmanifest_228980.acf"),
            r#""AppState"
{
	"appid"		"228980"
	"name"		"Steamworks Common Redistributables"
	"installdir"		"Steamworks Shared"
}"#,
        )
        .unwrap();
        std::fs::create_dir_all(common.join("Steamworks Shared")).unwrap();
        let games = games_in_library(&dir);
        assert_eq!(games.len(), 1, "{games:?}");
        assert_eq!(games[0].app_id, 209000);
        assert_eq!(games[0].name, "Batman: Arkham Origins");
        assert_eq!(games[0].last_played, 1_700_000_000);
        assert_eq!(games[0].size_on_disk, 12345);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_image_prefers_the_cached_capsule() {
        let dir = std::env::temp_dir().join(format!("texmod2-art-{}", std::process::id()));
        let cache = dir.join("appcache").join("librarycache");
        let app = cache.join("209000");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("header.jpg"), b"jpg").unwrap();
        let got = header_image_in_root(&dir, 209000);
        assert_eq!(got, Some(app.join("header.jpg")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opt-in against a real library: set `TEXMOD2_TEST_STEAM_EXE` to any game
    /// executable inside `steamapps\common\...`.
    #[test]
    fn detects_a_real_steam_install_when_asked() {
        let Some(exe) = std::env::var_os("TEXMOD2_TEST_STEAM_EXE") else {
            return;
        };
        let exe = PathBuf::from(exe);
        let app = detect(&exe).unwrap_or_else(|| panic!("no Steam app for {}", exe.display()));
        assert!(app.app_id > 0);
        #[cfg(windows)]
        assert!(app.steam_exe.is_file(), "{}", app.steam_exe.display());
        #[cfg(not(windows))]
        assert!(!app.launch_prefix.is_empty());
        assert!(app.library.join("steamapps").is_dir());
    }

    #[test]
    fn builds_the_steam_launch_command() {
        let app = SteamApp {
            app_id: 209000,
            steam_exe: PathBuf::from("C:/Games/Steam/steam.exe"),
            library: PathBuf::from("C:/Games/Steam"),
            launch_prefix: Vec::new(),
        };
        let args = [
            OsString::from("-dx9"),
            OsString::from("-directx9"),
            OsString::from("-d3d9"),
        ];
        let cmd = steam_command(&app, &args);
        let got: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert_eq!(got, ["-applaunch", "209000", "-dx9", "-directx9", "-d3d9"]);
        assert_eq!(
            cmd.get_program().to_string_lossy(),
            "C:/Games/Steam/steam.exe"
        );
    }

    #[test]
    fn builds_the_flatpak_launch_command() {
        let app = SteamApp {
            app_id: 209000,
            steam_exe: PathBuf::from("flatpak"),
            library: PathBuf::from("/home/u/.var/app/com.valvesoftware.Steam/.local/share/Steam"),
            launch_prefix: vec![
                "flatpak".into(),
                "run".into(),
                "com.valvesoftware.Steam".into(),
            ],
        };
        let args = [OsString::from("-dx9")];
        let cmd = steam_command(&app, &args);
        let got: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            got,
            [
                "run",
                "com.valvesoftware.Steam",
                "-applaunch",
                "209000",
                "-dx9"
            ]
        );
        assert_eq!(cmd.get_program().to_string_lossy(), "flatpak");
    }

    #[test]
    fn splits_override_commands_with_quotes() {
        assert_eq!(
            split_command(r#"flatpak run "com.valvesoftware.Steam""#),
            ["flatpak", "run", "com.valvesoftware.Steam"]
        );
        assert_eq!(split_command("  steam  "), ["steam"]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn override_command_replaces_the_stored_prefix() {
        let app = SteamApp {
            app_id: 7,
            steam_exe: PathBuf::from("steam"),
            library: PathBuf::from("/games/Steam"),
            launch_prefix: vec!["steam".into()],
        };
        assert_eq!(
            launch_tokens_with(&app, Some("custom-steam --headless")),
            ["custom-steam", "--headless"]
        );
        assert_eq!(launch_tokens_with(&app, None), ["steam"]);
    }

    #[test]
    fn finds_the_proton_prefix_and_config() {
        let dir = std::env::temp_dir().join(format!("texmod2-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let compat = dir.join("steamapps").join("compatdata").join("209000");
        std::fs::create_dir_all(compat.join("pfx")).unwrap();
        std::fs::write(compat.join("config_info"), b"proton").unwrap();
        let app = SteamApp {
            app_id: 209000,
            steam_exe: PathBuf::from("steam"),
            library: dir.clone(),
            launch_prefix: vec!["steam".into()],
        };
        assert_eq!(app.prefix(), Some(compat.join("pfx")));
        assert_eq!(app.proton_config(), Some(compat.join("config_info")));
        assert!(app.uses_proton());

        let other = SteamApp {
            app_id: 123,
            launch_prefix: Vec::new(),
            ..app.clone()
        };
        assert_eq!(other.prefix(), None);
        assert!(!other.uses_proton());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_proton_tool_mapping_in_config_vdf() {
        let config = r#"
"InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"209000"
					{
						"name"		"proton_9"
						"config"	""
					}
				}
			}
		}
	}
}"#;
        assert!(config_mentions_compat_tool(config, 209000));
        assert!(!config_mentions_compat_tool(config, 123));
    }

    #[cfg(not(windows))]
    #[test]
    fn includes_native_and_flatpak_steam_roots() {
        let roots = linux_steam_roots_from_home(Path::new("/home/u"));
        assert_eq!(
            roots,
            [
                PathBuf::from("/home/u/.steam/steam"),
                PathBuf::from("/home/u/.steam/root"),
                PathBuf::from("/home/u/.local/share/Steam"),
                PathBuf::from("/home/u/.var/app/com.valvesoftware.Steam/.local/share/Steam"),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn detects_manifest_without_steam_executable() {
        let dir = std::env::temp_dir().join(format!("texmod2-steamdetect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game_dir = dir.join("steamapps").join("common").join("Demo Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Demo.exe");
        std::fs::write(&exe, b"exe").unwrap();
        std::fs::write(
            dir.join("steamapps").join("appmanifest_424242.acf"),
            r#""AppState"
{
	"appid"		"424242"
	"name"		"Demo Game"
	"installdir"		"Demo Game"
}"#,
        )
        .unwrap();
        let app = detect(&exe).expect("detected via manifest");
        assert_eq!(app.app_id, 424242);
        assert_eq!(app.library, dir);
        assert!(!app.launch_prefix.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
